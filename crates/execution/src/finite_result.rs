use crate::{
    Components,
    backtest_result::cluster_summary,
    model::*,
    perpetual::{
        funding_cutoff, funding_slot_key, mark_fact, nanos, uses_explicit_funding_timing,
        validate_admission_after_funding, validate_funding_input,
    },
    perpetual_fees::{Fees, fill_day},
    planning::{
        admission_quantity_precision, allocation_before, allocation_witness,
        checked_admission_request, validate_fill_price,
    },
    reconciliation::{compare_snapshot_totals, fee_application_entry},
    working::equity_points_for_hashes,
};
use bigdecimal::BigDecimal;
use onlyalpha_broker::source_recovery::FundingSourceTrace;
use onlyalpha_domain::{
    base::OnlyDomainModel,
    enums::OnlyOrderStatus,
    execution::OnlyOrderSnapshot,
    funding::{FundingCutoff, FundingReplay},
    identifiers::OnlyInstrumentId,
    market::OnlyBar,
    market_source::FundingObservation,
    numeric::OnlyDecimal,
    time::OnlyTimestamp,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, btree_map::Entry},
    ops::RangeInclusive,
};

pub struct VerifiedFiniteBacktestResult {
    equity_points: Vec<Value>,
    closed_cycles: BTreeMap<String, usize>,
}

impl VerifiedFiniteBacktestResult {
    pub fn equity_points(&self) -> &[Value] {
        &self.equity_points
    }

    /// 消费复核结果并移交完整权益序列。
    pub fn into_equity_points(self) -> Vec<Value> {
        self.equity_points
    }

    pub fn closed_cycles(&self) -> &BTreeMap<String, usize> {
        &self.closed_cycles
    }
}

/// Checks the retained finite Execution transcript against its frozen inputs.
/// Results bound to an original Broker source require
/// `verify_finite_backtest_result_with_funding_source`.
pub fn verify_finite_backtest_result(
    result: &Value,
    account_checkpoint: &Value,
    configuration: &Value,
    kernel_artifact: &str,
    input_pin: &str,
    initial_ns: i64,
    final_ns: i64,
) -> Result<VerifiedFiniteBacktestResult, Error> {
    verify_finite_result(
        result,
        account_checkpoint,
        Components::new(configuration.clone())?,
        kernel_artifact,
        input_pin,
        initial_ns..=final_ns,
        None,
    )
}

/// Original Broker artifact and independently pinned digest from the frozen Run.
pub struct FiniteFundingSource<'a, F> {
    pub bytes: &'a [u8],
    pub expected_digest: &'a str,
    pub frozen_bar: F,
}

/// Cold-read funded finite results using the Broker source's original birth and publication order.
pub fn verify_finite_backtest_result_with_funding_source<B: std::borrow::Borrow<OnlyBar>>(
    result: &Value,
    account_checkpoint: &Value,
    configuration: std::sync::Arc<Value>,
    kernel_artifact: &str,
    input_pin: &str,
    window: RangeInclusive<i64>,
    evidence: FiniteFundingSource<'_, impl FnMut(u64) -> Option<B>>,
) -> Result<VerifiedFiniteBacktestResult, Error> {
    let broker_source = text(&configuration["perpetual"]["execution_source_binding"])?;
    let original = boundary(
        if configuration["schema_version"] == 3 && configuration.get("minute_input_pin").is_some() {
            FundingSourceTrace::read_minute(
                evidence.bytes,
                evidence.expected_digest,
                broker_source,
                evidence.frozen_bar,
            )
        } else {
            FundingSourceTrace::read(
                evidence.bytes,
                evidence.expected_digest,
                broker_source,
                evidence.frozen_bar,
            )
        },
    )?;
    verify_finite_result(
        result,
        account_checkpoint,
        Components::new(configuration)?,
        kernel_artifact,
        input_pin,
        window,
        Some(&original),
    )
}

impl Components {
    /// 核对配置 5 留存的经济正文与账户检查点。调用方仍须复验场所、行情与策略来源。
    pub fn verify_next_open_result(
        result: &Value,
        account_checkpoint: &Value,
        run: &Value,
        frozen: &Value,
        policy: &Value,
        window: RangeInclusive<i64>,
        protocol: &[Value],
    ) -> Result<VerifiedFiniteBacktestResult, Error> {
        let input_pin = text(&result["manifest"]["input_pin"])?;
        let genesis = Self::for_next_open(
            frozen["configuration"].clone(),
            run,
            frozen,
            input_pin,
            policy,
        )?;
        let checked = verify_finite_result(
            result,
            account_checkpoint,
            genesis,
            text(&run["kernel_artifact"])?,
            input_pin,
            window,
            None,
        )?;
        verify_next_open_protocol(result, run, protocol)?;
        Ok(checked)
    }
}

// Broker 核对了每个整单的原协议顺序。这里把准入、受理和成交的回执
// 逐条关联到已复核的交易输入，重新计算 Run 绑定下的原始载荷摘要。
fn verify_next_open_protocol(result: &Value, run: &Value, protocol: &[Value]) -> Result<(), Error> {
    let invalid = || err("RESULT_NEXT_OPEN_PROTOCOL");
    let binding = hash(run);
    let configuration = text(&run["configuration"])?;
    let mut applied = array(&result["facts"])?.iter().filter(|fact| {
        matches!(
            fact["input"]["op"].as_str(),
            Some("ADMIT" | "ACCEPT" | "FILL")
        )
    });
    let (groups, remainder) = protocol.as_chunks::<7>();
    let orders = array(&result["orders"])?;
    if groups.len() != orders.len() || !remainder.is_empty() {
        return Err(invalid());
    }
    for (records, order) in groups.iter().zip(orders) {
        let intent = &records[0]["event"]["intent"];
        let mut check = |op: &str, receipt: &Value| {
            let fact = applied.next().ok_or_else(invalid)?;
            let input = &fact["input"];
            let digest = text(&fact["transaction"])?
                .strip_prefix("ETX-")
                .ok_or_else(invalid)?;
            let payload = crate::working::finite_input_fingerprint(
                Some(&binding),
                configuration,
                uint(&fact["sequence"])?,
                digest,
            );
            if input["op"] != op
                || receipt["transaction"] != fact["transaction"]
                || receipt["payload_hash"] != payload
            {
                return Err(invalid());
            }
            Ok(input)
        };
        let admission = check("ADMIT", intent)?;
        let command = &intent["command"];
        if command["order"] != admission["payload"]["order"]
            || command["request"] != admission["payload"]["request"]
            || command["client"] != order["snapshot"]["client_order_id"]["value"]
            || records[0]["event"]["admitted_at"] != admission["time"]
        {
            return Err(invalid());
        }
        for (i, op) in ["ACCEPT", "FILL"].into_iter().enumerate() {
            let receipt = &records[5 + i]["event"]["receipt"];
            let input = check(op, receipt)?;
            if receipt["status"] != "APPLIED"
                || records[3 + i]["event"]["facts"][0] != input["broker_record"]
            {
                return Err(invalid());
            }
        }
    }
    if applied.next().is_some() {
        return Err(invalid());
    }
    Ok(())
}

// 对账户命令涉及的分钟报价只保留行号。每轮顺序扫描都从不可变原页重读，
// 缺失的命令不能让估值或保证金义务消失，持仓复演将核对实际产生的每一项义务。
struct FactStream<'a> {
    flat: &'a [Value],
    pages: Option<&'a Value>,
    hashes: Cow<'a, [Value]>,
    lookup: BTreeMap<&'a str, usize>,
}

type FactRows<'a> = Box<dyn Iterator<Item = Result<Cow<'a, Value>, Error>> + 'a>;

impl<'a> FactStream<'a> {
    fn open(result: &'a Value, minute: bool) -> Result<Self, Error> {
        let facts = &result["facts"];
        if !minute {
            let retained = array(facts)?;
            // 平面正文先核交易及事实，再核清单，保持错误归属及原有拒绝次序。
            let hashes = retained
                .iter()
                .map(|fact| {
                    let cause = text(&fact["transaction"])?
                        .strip_prefix("ETX-")
                        .ok_or_else(|| err("RESULT_FINITE_FACT"))?;
                    Ok(Value::String(cause.to_owned()))
                })
                .collect::<Result<Vec<_>, Error>>()?;
            return Ok(Self {
                flat: retained,
                pages: None,
                hashes: Cow::Owned(hashes),
                lookup: BTreeMap::new(),
            });
        }
        let hashes = array(&result["manifest"]["inputs"])?;
        let commands = array(&result["runtime_performance"]["timeline"])?
            .iter()
            .filter_map(|p| p["provenance"]["upstream_cause"].as_str())
            .collect::<BTreeSet<_>>();
        // 目录只用于定位。下方首次扫描仍从原件核对每一行的交易身份、应用锚点和唯一性，
        // 完成前不允许按清单回查。无需为找到少量账户命令而额外展开全窗。
        let lookup = hashes
            .iter()
            .enumerate()
            .filter_map(|(index, hash)| {
                let cause = hash.as_str()?;
                commands.contains(cause).then_some((cause, index))
            })
            .collect();
        Ok(Self {
            flat: &[],
            pages: Some(facts),
            hashes: Cow::Borrowed(hashes),
            lookup,
        })
    }

    fn read(
        pages: &Value,
        n: usize,
    ) -> Result<impl Iterator<Item = Result<Value, Error>> + '_, Error> {
        let invalid = |_| err("RESULT_FINITE_FACT_PAGE");
        Ok(
            onlyalpha_domain::execution_history::economic_page_rows(pages, n)
                .map_err(invalid)?
                .map(move |row| row.map_err(invalid)),
        )
    }

    fn rows(&self) -> Result<FactRows<'_>, Error> {
        Ok(match self.pages {
            Some(pages) => Box::new(Self::read(pages, self.len())?.map(|row| row.map(Cow::Owned))),
            None => Box::new(self.flat.iter().map(|v| Ok(Cow::Borrowed(v)))),
        })
    }

    fn len(&self) -> usize {
        self.hashes.len()
    }
}

// 各轮按已核对的输入顺序回查。估值及其保证金指令可以共用同一行。
#[derive(Default)]
struct ReferencePage {
    first: usize,
    rows: Vec<Value>,
}

impl ReferencePage {
    fn input<'a>(
        &'a mut self,
        facts: &FactStream<'_>,
        cause: &str,
        retained: &'a Value,
    ) -> Result<&'a Value, Error> {
        use onlyalpha_domain::execution_history::{ECONOMIC_PAGE_ROWS, economic_page_range};
        if !retained.is_null() {
            return Ok(retained);
        }
        let missing = || err("RESULT_ACCOUNT_CAUSE");
        let index = *facts.lookup.get(cause).ok_or_else(missing)?;
        let first = index / ECONOMIC_PAGE_ROWS * ECONOMIC_PAGE_ROWS;
        if self.first != first || self.rows.is_empty() {
            let invalid = |_| err("RESULT_FINITE_FACT_PAGE");
            let end = first.saturating_add(ECONOMIC_PAGE_ROWS).min(facts.len());
            self.rows =
                economic_page_range(facts.pages.ok_or_else(missing)?, facts.len(), first..end)
                    .map_err(invalid)?
                    .collect::<Result<_, _>>()
                    .map_err(invalid)?;
            self.first = first;
        }
        let row = self.rows.get(index - first).ok_or_else(missing)?;
        if text(&row["transaction"])?.strip_prefix("ETX-") != Some(cause) {
            return Err(missing());
        }
        Ok(&row["input"])
    }
}

fn verify_finite_result(
    result: &Value,
    account_checkpoint: &Value,
    mut genesis: Components,
    kernel_artifact: &str,
    input_pin: &str,
    window: RangeInclusive<i64>,
    original: Option<&FundingSourceTrace>,
) -> Result<VerifiedFiniteBacktestResult, Error> {
    let (initial_ns, final_ns) = window.into_inner();
    genesis.enable_minute_marks()?;
    row(
        result,
        &[
            "semantic_version",
            "completion_scope",
            "scope",
            "manifest",
            "source",
            "run",
            "closure",
            "execution",
            "runtime_performance",
            "final_account",
            "final_positions",
            "final_allocations",
            "final_ledgers",
            "orders",
            "trades",
            "facts",
            "cluster_results",
            "account_equity_timeline",
            "cluster_equity_timelines",
            "reconciliation",
            "diagnostics",
        ],
    )?;
    // 目录只用于绑定结果。所有经济校验和摘要都使用由调用方独立提供的冻结原文。
    let frozen = std::sync::Arc::clone(&genesis.config);
    let configuration = frozen.as_ref();
    if configuration
        .get("minute_input_pin")
        .is_some_and(|pin| pin != input_pin)
        || &result["scope"] != genesis.transcript_scope()?.as_ref()
        || configuration["runtime_kind"] != "BACKTEST"
        || result["semantic_version"] != "BACKTEST_RESULT@1"
        || result["completion_scope"] != "EXECUTION_TRANSCRIPT"
        || result["diagnostics"] != json!([])
        || initial_ns > final_ns
    {
        return Err(err("RESULT_FINITE_SCOPE"));
    }
    let initial = OnlyTimestamp::from_unix_nanos(initial_ns.into());
    let initial_time = initial.to_record();
    let final_time = OnlyTimestamp::from_unix_nanos(final_ns.into()).to_record();
    if result["run"]
        != json!({"status":"COMPLETED","requested_outcome":{"schema_version":1,"status":"COMPLETED","reason":null},"initial_time":initial_time,"final_time":final_time})
    {
        return Err(err("RESULT_FINITE_RUN"));
    }
    fp(&json!(kernel_artifact))?;
    fp(&json!(input_pin))?;
    let facts = FactStream::open(
        result,
        configuration["schema_version"] == 3 && configuration.get("minute_input_pin").is_some(),
    )?;
    let orders = array(&result["orders"])?;
    let trades = array(&result["trades"])?;
    let perpetual_epoch = (configuration["schema_version"] == 3)
        .then(|| genesis.perpetual_epoch_ns())
        .transpose()?;
    let terms = &configuration["perpetual"];
    let explicit_timing = uses_explicit_funding_timing(configuration);
    let market_cut = perpetual_epoch.map(|_| genesis.funding_cut()).transpose()?;
    let funding_candidates = if explicit_timing {
        let trace = original.ok_or_else(|| err("RESULT_FINITE_FUNDING_SOURCE_REQUIRED"))?;
        let terminal = u64::try_from(final_ns).map_err(|_| err("RESULT_FINITE_FUNDING_DRAIN"))?;
        if trace.drain_at_ns() != Some(terminal) {
            return Err(err("RESULT_FINITE_FUNDING_DRAIN"));
        }
        let replay = FundingReplay::from_record(&terms["funding_replay"])?;
        let sample = replay.sample();
        if sample.end > terminal
            || sample.end != trace.economic_market_window().end
            || !trace.has_market_opening(sample.start)
        {
            return Err(err("RESULT_FINITE_FUNDING_SLOT_WINDOW"));
        }
        Some(verify_funding_candidates(
            market_cut.as_ref().expect("validated perpetual source"),
            &replay,
            terminal,
        )?)
    } else {
        None
    };
    let mut inputs = Vec::with_capacity(facts.len());
    let mut applied = Vec::with_capacity(facts.len());
    let mut input_ids = HashSet::with_capacity(facts.len());
    let mut source_refs = HashSet::with_capacity(facts.len());
    let mut causes = HashSet::with_capacity(facts.len());
    let mut broker_facts = BTreeMap::<String, (&Value, u64)>::new();
    let mut broker_fills = BTreeMap::new();
    let mut market_facts = BTreeMap::new();
    // 规范分钟原件已证明每个角色和可见时刻唯一。位图只计覆盖，不替代逐行来源核验。
    let reference_count = market_cut
        .as_deref()
        .and_then(crate::MarketSourceCut::minute_reference_count);
    let mut seen = vec![0_u8; reference_count.unwrap_or_default() / 2];
    let minute_start = if reference_count.is_some() {
        uint(&configuration["perpetual"]["funding_replay"]["sample_start_ns"])?
    } else {
        0
    };
    let mut input_digest = Sha256::new();
    input_digest.update(b"[");
    let mut last_mark: Option<onlyalpha_domain::market::OnlyReferencePriceFact> = None;
    let mut funding_boundaries = BTreeSet::new();
    let mut covered_slots = BTreeSet::new();
    let mut funding_prefixes = serde_json::Map::new();
    let mut settled_through = None;
    let mut last_reference_order = None;
    let mut expected_trades = Vec::new();
    let mut previous = 0;
    let mut anchor_check = Ok(());
    // 只有非行情事实要跨行借用。原始数组可直接借用，分页输入在首轮核验中移动到
    // 固定槽位，报价正文随当前行释放，后续独立复演另开原页。
    let mut retained_rows = vec![
        Value::Null;
        if facts.pages.is_some() {
            facts.len()
        } else {
            0
        }
    ];
    let mut slots = retained_rows.iter_mut();
    for (index, row) in facts.rows()?.enumerate() {
        let quote;
        let (fact, retained) = match row? {
            Cow::Borrowed(fact) => (fact, fact),
            Cow::Owned(fact) if matches!(fact["input"]["op"].as_str(), Some("MARK" | "INDEX")) => {
                quote = fact;
                (&quote, &Value::Null)
            }
            Cow::Owned(fact) => {
                let slot = slots.next().ok_or_else(|| err("RESULT_FINITE_FACT_PAGE"))?;
                *slot = fact;
                (&*slot, &*slot)
            }
        };
        fields(fact, &["sequence", "transaction", "input"])?;
        let input = &fact["input"];
        // 分页行受单页字节上限约束，复用下方原文摘要所需的同一份编码。
        // 平面输入仍先验证长度，避免预分配无界输出。
        let encoded = facts
            .pages
            .is_some()
            .then(|| onlyalpha_json::compact_bytes(input));
        let runtime_sequence =
            genesis.validate_input_size(input, encoded.as_ref().map(Vec::len))?;
        let time = input["time"]
            .as_i64()
            .ok_or_else(|| err("RESULT_INPUT_TIME"))?;
        let cause = text(&facts.hashes[index])?;
        let canonical = encoded.unwrap_or_else(|| onlyalpha_json::compact_bytes(input));
        if index != 0 {
            input_digest.update(b",");
        }
        input_digest.update(&canonical);
        let op = text(&input["op"])?;
        let valid_operation = if perpetual_epoch.is_some() {
            matches!(
                op,
                "ADMIT"
                    | "SUBMISSION"
                    | "ACCEPT"
                    | "CANCEL"
                    | "FILL"
                    | "TERMINAL"
                    | "MARK"
                    | "INDEX"
                    | "FUNDING"
            )
        } else {
            matches!(
                op,
                "ADMIT"
                    | "SUBMISSION"
                    | "ACCEPT"
                    | "CANCEL"
                    | "FILL"
                    | "TERMINAL"
                    | "VALUATION"
                    | "SETTLEMENT_MATURITY"
            )
        };
        if !valid_operation
            || !input["payload"].is_object()
            || text(&input["trading_day"])?.len() != 10
            || uint(&input["day_index"])? == 0
            || !(initial_ns..=final_ns).contains(&time)
            || runtime_sequence <= previous
            || !input_ids.insert(text(&input["input_id"])?.to_owned())
            || !source_refs.insert(text(&input["source_ref"])?.to_owned())
            || fact["sequence"] != index + 1
            || text(&fact["transaction"])?.strip_prefix("ETX-") != Some(cause)
            || cause != hash_canonical(&canonical)
            || !causes.insert(cause)
        {
            return Err(err("RESULT_FINITE_FACT"));
        }
        previous = runtime_sequence;
        // 保留原错误优先级。逐笔用同一条已重新散列的原文核对应用顺序，避免再次展开整套页。
        if let Some(trace) = original
            && anchor_check.is_ok()
        {
            anchor_check = verify_original_anchor(trace, index, fact);
        }
        inputs.push(&retained["input"]);
        if let Some(epoch) = perpetual_epoch {
            genesis.validate_perpetual_input_context(input, epoch)?;
            if op == "ADMIT" {
                if let Some(settled) = settled_through {
                    validate_admission_after_funding(uint(&input["time"])?, settled)?;
                }
                genesis.validate_perpetual_admission_request(input)?;
            }
            if matches!(op, "ACCEPT" | "FILL" | "TERMINAL") {
                let identity = genesis.validate_perpetual_broker_input(input)?;
                let broker = &retained["input"]["payload"]["broker"];
                let applied_at = uint(&input["time"])?;
                match broker_facts.entry(identity.identity().to_owned()) {
                    Entry::Occupied(original) => {
                        if original.get().0 != broker {
                            return Err(err("RESULT_FINITE_BROKER_FACT"));
                        }
                        continue;
                    }
                    Entry::Vacant(entry) => {
                        entry.insert((broker, applied_at));
                    }
                }
                if op == "FILL" {
                    broker_fills.insert(
                        identity.identity().to_owned(),
                        (&broker["record"], applied_at),
                    );
                }
            }
            if matches!(op, "MARK" | "INDEX" | "FUNDING") {
                let payload = &input["payload"];
                let raw = &payload["fact"];
                let identity = id(&raw["fact_id"])?;
                let cut = market_cut.as_ref().expect("perpetual market cut");
                if !cut.contains(raw) {
                    return Err(err("RESULT_FINITE_MARKET_FACT"));
                }
                let duplicate = if facts.pages.is_some() && matches!(op, "MARK" | "INDEX") {
                    // 原件已按身份核验；checked_reference 还会按角色核对整行与可见时刻。
                    let invalid = || err("RESULT_FINITE_MARKET_FACT");
                    let at = uint(&input["time"])?
                        .checked_sub(minute_start)
                        .ok_or_else(invalid)?;
                    if !at.is_multiple_of(60_000_000_000) {
                        return Err(invalid());
                    }
                    let slot = boundary(usize::try_from(at / 60_000_000_000))?
                        .checked_sub(1)
                        .ok_or_else(invalid)?;
                    let entry = seen.get_mut(slot).ok_or_else(invalid)?;
                    let bit = if op == "MARK" { 1 } else { 2 };
                    let repeat = *entry & bit != 0;
                    *entry |= bit;
                    repeat
                } else {
                    let original = &retained["input"];
                    let key = (
                        text(&original["op"])?,
                        id(&original["payload"]["fact"]["fact_id"])?,
                    );
                    let previous = market_facts.insert(key, &original["payload"]);
                    if previous.is_some_and(|original| original != payload) {
                        return Err(err("RESULT_FINITE_MARKET_FACT"));
                    }
                    previous.is_some()
                };
                if matches!(op, "MARK" | "INDEX") {
                    let reference = genesis.checked_reference(input, op)?;
                    let market = genesis
                        .perpetual_market
                        .as_ref()
                        .expect("validated perpetual market");
                    if let Some(visible) = market.required_references.get(identity)
                        && uint(&input["time"])? != *visible
                    {
                        return Err(err("RESULT_FINITE_REFERENCE_VISIBILITY"));
                    }
                    if cut.funding_timing(identity).is_some() {
                        return Err(err("RESULT_FINITE_MARKET_FACT"));
                    }
                    if duplicate {
                        continue;
                    }
                    let (economic, priority, source_sequence, _) = reference.stable_order();
                    let order = (
                        time,
                        economic,
                        priority,
                        source_sequence.clone(),
                        identity.to_owned(),
                    );
                    if last_reference_order
                        .as_ref()
                        .is_some_and(|last| &order < last)
                    {
                        return Err(err("RESULT_FINITE_REFERENCE_ORDER"));
                    }
                    last_reference_order = Some(order);
                    if op == "MARK"
                        && genesis.mark_advances_current(&reference, last_mark.as_ref())?
                    {
                        last_mark = Some(reference);
                    }
                } else {
                    let mark_id = id(&payload["mark_fact_id"])?;
                    let mark = market_facts
                        .get(&("MARK", mark_id))
                        .map(|payload| &payload["fact"]);
                    validate_funding_input(configuration, input, cut, mark, last_mark.as_ref())?;
                    if duplicate {
                        continue;
                    }
                    if !funding_boundaries.insert(funding_slot_key(cut, raw)?) {
                        return Err(err("RESULT_FINITE_MARKET_FACT"));
                    }
                    if let Some(candidates) = &funding_candidates {
                        let slot = cut
                            .funding_timing(identity)
                            .ok_or_else(|| err("RESULT_FINITE_FUNDING_SLOT_WINDOW"))?
                            .slot_ns();
                        let expected = candidates
                            .get(&slot)
                            .ok_or_else(|| err("RESULT_FINITE_FUNDING_SLOT_WINDOW"))?;
                        if expected.rate != raw || expected.mark != &payload["mark_fact"] {
                            return Err(err("RESULT_FINITE_FUNDING_FIRST_CANDIDATE"));
                        }
                        if !covered_slots.insert(slot) {
                            return Err(err("RESULT_FINITE_FUNDING_SLOT_DUPLICATE"));
                        }
                    }
                    let cutoff = funding_cutoff(cut, raw)?;
                    if let Some(trace) = original {
                        let visible = uint(&input["time"])?;
                        let binding =
                            text(&configuration["perpetual"]["execution_source_binding"])?;
                        let (origin, frontier) = funding_prefix(
                            trace,
                            &cutoff,
                            visible,
                            binding,
                            cut.fingerprint(),
                            &broker_fills,
                        )?;
                        if cut.funding_timing(identity).is_some() {
                            if result["source"]["funding_prefixes"][identity] != origin {
                                return Err(err("RESULT_FINITE_FUNDING_PREFIX"));
                            }
                            funding_prefixes.insert(identity.into(), origin);
                        }
                        let order = trace
                            .application_order()
                            .ok_or_else(|| err("RESULT_FINITE_APPLICATION_ORDER_MISSING"))?;
                        let (position, _, _) = order
                            .anchors()
                            .get(index)
                            .ok_or_else(|| err("RESULT_FINITE_APPLICATION_ORDER"))?;
                        if *position < frontier {
                            return Err(err("RESULT_FINITE_FUNDING_APPLICATION_FRONTIER"));
                        }
                    }
                    let through = cutoff.through_ns();
                    settled_through = Some(settled_through.unwrap_or(through).max(through));
                }
            }
        }
        applied.push((cause, &retained["input"]));
        if op == "FILL" {
            expected_trades.push(retained);
        }
    }
    if let Some(candidates) = &funding_candidates
        && covered_slots.len() != candidates.len()
    {
        return Err(err("RESULT_FINITE_FUNDING_SLOT_MISSING"));
    }
    let config_digest = genesis.configuration_fingerprint()?;
    input_digest.update(b"]");
    let input_digest = digest_hex(&input_digest.finalize());
    drop((input_ids, source_refs, causes));
    let mut source = json!({"schema_version":1,"kind":"UNPUBLISHED_MEMORY_EXECUTION","configuration":config_digest,"inputs":input_digest,"rows":facts.len()});
    let requires_original = explicit_timing || result["source"].get("broker_source_head").is_some();
    if requires_original || original.is_some() {
        let trace = original.ok_or_else(|| err("RESULT_FINITE_FUNDING_SOURCE_REQUIRED"))?;
        let expected_head = trace.head();
        if result["source"]["broker_source_head"] != expected_head {
            return Err(err("RESULT_FINITE_FUNDING_TRACE_HEAD"));
        }
        verify_completed_broker_relation(trace, &broker_facts)?;
        source["broker_source_head"] = json!(expected_head);
    }
    // 每个普通分钟事实均已按身份核对原文、角色和可见时点，且结算 MARK 不得冒充普通行。
    // 同一角色和分钟对应唯一身份，重复交付不能补足缺失的时槽。
    if seen.iter().any(|bits| *bits != 3) {
        return Err(err("RESULT_FINITE_REFERENCE_MISSING"));
    }
    if let Some(market) = &genesis.perpetual_market {
        for (id, visible) in &market.required_references {
            if i64::try_from(*visible).is_ok_and(|at| (initial_ns..=final_ns).contains(&at))
                && !market_facts.contains_key(&("MARK", id.as_str()))
                && !market_facts.contains_key(&("INDEX", id.as_str()))
            {
                return Err(err("RESULT_FINITE_REFERENCE_MISSING"));
            }
        }
    }
    if let Some(trace) = original {
        verify_original_application_order(trace, &config_digest, input_pin, &facts)?;
        anchor_check?;
    } else if let Some(market) = &genesis.perpetual_market {
        // Removing the result's source marker cannot certify a cross-type tie.
        let reference_times = inputs
            .iter()
            .filter_map(|input| {
                let reference = input["payload"]["fact"]["fact_id"].as_str()?;
                market.required_references.get(reference).copied()
            })
            .collect::<BTreeSet<_>>();
        if inputs.iter().any(|input| {
            matches!(
                input["op"].as_str(),
                Some("ADMIT" | "CANCEL" | "ACCEPT" | "FILL" | "TERMINAL" | "FUNDING")
            ) && input["time"]
                .as_u64()
                .is_some_and(|time| reference_times.contains(&time))
        }) {
            return Err(err("RESULT_FINITE_APPLICATION_ORDER_MISSING"));
        }
    }
    if !funding_prefixes.is_empty() {
        source["funding_prefixes"] = Value::Object(funding_prefixes);
    }
    let manifest = &result["manifest"];
    if !trades.iter().eq(expected_trades)
        || result["source"] != source
        || manifest.as_object().map(|m| m.len()) != Some(7)
        || manifest["schema_version"] != json!(1)
        || manifest["configuration"] != config_digest
        || manifest["kernel_artifact"] != kernel_artifact
        || manifest["input_pin"] != input_pin
        || manifest["initial_time"] != initial_time
        || manifest["final_time"] != final_time
        || manifest["inputs"].as_array().map(Vec::as_slice) != Some(facts.hashes.as_ref())
        || result["closure"]
            != json!({"complete":true,"observed":facts.len(),"expected":facts.len()})
        || result["execution"]
            != json!({"transaction_count":facts.len(),"order_count":orders.len(),"trade_count":trades.len()})
    {
        return Err(err("RESULT_FINITE_TRANSCRIPT"));
    }
    let initial_ledger = genesis.ledger.clone();
    let verified_trades = verify_orders_and_positions(
        result,
        &mut genesis,
        configuration,
        &inputs,
        &applied,
        &facts,
        market_cut.as_deref(),
    )?;
    let occurrences = expected_occurrences(
        &applied,
        &verified_trades,
        perpetual_epoch.is_some(),
        &facts,
    )?;
    // 只有时间线实际引用的报价需要回查。其余报价的应有命令已由独立估值逐项核对。
    let by_cause = applied
        .into_iter()
        .filter(|(cause, input)| !input.is_null() || facts.lookup.contains_key(cause))
        .collect();
    let equity_points = verify_account(
        result,
        &genesis,
        &initial,
        &by_cause,
        &facts,
        &occurrences,
        &verified_trades.fees,
    )?;
    verify_account_commands(
        result,
        account_checkpoint,
        &genesis,
        &by_cause,
        &facts,
        &verified_trades,
    )?;
    if let Some(cut) = &market_cut {
        let fingerprint = text(&result["runtime_performance"]["account_checkpoint"])?;
        let account = std::sync::Arc::make_mut(&mut genesis.account);
        boundary(account.restore_record_with_funding(
            account_checkpoint,
            fingerprint,
            &genesis.position,
            cut,
        ))?;
        if boundary(account.performance(&initial))?.into_record() != result["runtime_performance"] {
            return Err(err("RESULT_FINITE_ACCOUNT_PERFORMANCE"));
        }
    }
    let clusters = verify_ledgers(result, &genesis, &initial_ledger, &initial_time)?;
    let (totals, differences) = compare_snapshot_totals(
        &configuration["initial_cash"],
        &result["final_account"],
        array(&result["final_ledgers"])?.iter(),
        &clusters,
        genesis.precision,
    )?;
    if !differences.is_empty()
        || result["reconciliation"]
            != json!({"schema_version":1,"source":source,"status":"MATCHED","totals":totals,"differences":[]})
    {
        return Err(err("RESULT_FINITE_RECONCILIATION"));
    }
    verified_trades.admission_check?;
    Ok(VerifiedFiniteBacktestResult {
        equity_points,
        closed_cycles: verified_trades.closed_cycles,
    })
}

fn verify_original_application_order(
    trace: &FundingSourceTrace,
    config_digest: &str,
    input_pin: &str,
    facts: &FactStream<'_>,
) -> Result<(), Error> {
    let original = trace
        .application_order()
        .ok_or_else(|| err("RESULT_FINITE_APPLICATION_ORDER_MISSING"))?;
    if !original.matches_run(config_digest, input_pin) {
        return Err(err("RESULT_FINITE_APPLICATION_ORDER_BINDING"));
    }
    let invalid = || err("RESULT_FINITE_APPLICATION_ORDER");
    if original.anchors().len() != facts.len() {
        return Err(invalid());
    }
    Ok(())
}

fn verify_original_anchor(
    trace: &FundingSourceTrace,
    index: usize,
    fact: &Value,
) -> Result<(), Error> {
    let invalid = || err("RESULT_FINITE_APPLICATION_ORDER");
    let (position, identity, digest) = trace
        .application_order()
        .and_then(|order| order.anchors().get(index))
        .ok_or_else(invalid)?;
    let input = &fact["input"];
    // The transcript's initial scan has already rehashed this exact input.
    if input["input_id"] != *identity
        || text(&fact["transaction"])?.strip_prefix("ETX-") != Some(digest.as_str())
    {
        return Err(invalid());
    }
    let time = uint(&input["time"])?;
    match text(&input["op"])? {
        "MARK" | "INDEX" => {
            // With a tied Bar the reference was delivered immediately before the
            // Bar advance. With only a tied CLOCK it followed the CLOCK advance.
            if let Some(bar) = trace.bar_step_at(time) {
                if position.checked_add(1) != Some(bar) {
                    return Err(invalid());
                }
            } else if trace
                .clock_step_at(time)
                .is_some_and(|clock| *position != clock)
            {
                return Err(invalid());
            }
        }
        "ACCEPT" | "FILL" | "TERMINAL" => {
            let broker_id = id(&input["payload"]["broker"]["id"])?;
            if trace
                .publication_step(broker_id)
                .is_none_or(|published| published > *position)
            {
                return Err(invalid());
            }
        }
        op @ ("ADMIT" | "CANCEL") => {
            let verb = if op == "ADMIT" { "SUBMIT" } else { "CANCEL" };
            let command_id = format!("{verb}-{digest}");
            if position
                .checked_add(1)
                .is_none_or(|next| trace.command_step(&command_id) != Some(next))
                || (op == "ADMIT" && trace.bar_step_at(time).is_none_or(|bar| *position < bar))
            {
                return Err(invalid());
            }
        }
        _ => {}
    }
    Ok(())
}

fn verify_completed_broker_relation(
    trace: &FundingSourceTrace,
    applied: &BTreeMap<String, (&Value, u64)>,
) -> Result<(), Error> {
    let unrelated = || err("RESULT_FINITE_BROKER_RELATION");
    let mut matched = 0;
    for original in trace.completed_venue_facts() {
        let (identity, record, published_at) = boundary(original)?;
        let (broker, applied_at) = applied.get(identity).ok_or_else(unrelated)?;
        if *applied_at < published_at || &broker["record"] != record {
            return Err(unrelated());
        }
        matched += 1;
    }
    if matched != applied.len() {
        return Err(unrelated());
    }
    Ok(())
}

fn verify_funding_candidates<'a>(
    cut: &'a crate::MarketSourceCut,
    replay: &FundingReplay,
    terminal: u64,
) -> Result<BTreeMap<u64, FundingObservation<'a>>, Error> {
    let mut slots = BTreeMap::<u64, FundingObservation<'_>>::new();
    for observation in cut.funding_observations(replay, terminal)? {
        match slots.entry(observation.timing.slot_ns()) {
            Entry::Vacant(entry) => {
                entry.insert(observation);
            }
            Entry::Occupied(entry) if entry.get().meaning == observation.meaning => {}
            Entry::Occupied(_) => return Err(err("RESULT_FINITE_FUNDING_CONFLICT")),
        }
    }
    if slots.len() as u64 != replay.slot_count() {
        return Err(err("RESULT_FINITE_FUNDING_SLOT_MISSING"));
    }
    Ok(slots)
}

fn funding_prefix(
    trace: &FundingSourceTrace,
    cutoff: &FundingCutoff,
    visible: u64,
    binding: &str,
    source_cut: &str,
    applied: &BTreeMap<String, (&Value, u64)>,
) -> Result<(Value, u64), Error> {
    let history = boundary(trace.funding_history_at(cutoff, visible))?;
    let (closure, original) = boundary(history.funding_closure_at(binding, cutoff, visible))?;
    let mut matched = 0;
    for (id, (record, applied_at)) in applied {
        let digest = onlyalpha_broker::digest(record);
        if cutoff.includes(uint(&record["ts_event"])?, &digest)? {
            if *applied_at > visible || original.get(id) != Some(&digest) {
                return Err(err("RESULT_FINITE_FUNDING_TRADE_RELATION"));
            }
            matched += 1;
        }
    }
    if matched != original.len() {
        return Err(err("RESULT_FINITE_FUNDING_TRADE_MISSING"));
    }
    // Original steps may share the same visibility nanosecond. Application
    // must reach the crossing and every first publication in this prefix.
    let frontier =
        original
            .keys()
            .try_fold(uint(&closure["sequence"])?, |frontier, identity| {
                let published = trace
                    .publication_step(identity)
                    .ok_or_else(|| err("RESULT_FINITE_FUNDING_APPLICATION_FRONTIER"))?;
                Ok::<_, Error>(frontier.max(published))
            })?;
    Ok((
        json!({"source_cut":source_cut,"economic_prefix":closure}),
        frontier,
    ))
}

fn array(value: &Value) -> Result<&[Value], Error> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| err("RESULT_FINITE_ARRAY"))
}

fn fields(value: &Value, keys: &[&str]) -> Result<(), Error> {
    if !value
        .as_object()
        .is_some_and(|map| map.len() == keys.len() && keys.iter().all(|key| map.contains_key(*key)))
    {
        return Err(err("RESULT_FINITE_FIELDS"));
    }
    Ok(())
}

fn same_fields(value: &Value, template: &Value) -> Result<(), Error> {
    if !value
        .as_object()
        .zip(template.as_object())
        .is_some_and(|(value, template)| value.keys().eq(template.keys()))
    {
        return Err(err("RESULT_FINITE_FIELDS"));
    }
    Ok(())
}

fn fixed(value: &Value, precision: u8) -> Result<BigDecimal, Error> {
    let n = exact(value)?;
    if *value != n.with_scale(i64::from(precision)).to_plain_string() {
        return Err(err("RESULT_FINITE_AMOUNT"));
    }
    Ok(n)
}

fn analytical(value: &Value, precision: u8) -> Result<(), Error> {
    if *value != exact_record(&exact(value)?, precision) {
        return Err(err("RESULT_FINITE_AMOUNT"));
    }
    Ok(())
}

fn flags(value: &Value) -> Result<BTreeSet<&str>, Error> {
    let rows = array(value)?;
    let names = rows.iter().map(text).collect::<Result<BTreeSet<_>, _>>()?;
    if !rows
        .iter()
        .filter_map(Value::as_str)
        .eq(names.iter().copied())
    {
        return Err(err("RESULT_FINITE_FLAGS"));
    }
    Ok(names)
}

#[derive(Default)]
struct ExpectedOccurrences<'a> {
    account: Vec<(&'a str, &'static str, String)>,
    margin: BTreeSet<&'a str>,
}

fn expected_occurrences<'a>(
    inputs: &[(&'a str, &'a Value)],
    trades: &VerifiedTrades<'a>,
    perpetual: bool,
    facts: &FactStream<'_>,
) -> Result<ExpectedOccurrences<'a>, Error> {
    let mut expected = ExpectedOccurrences::default();
    let mut funded_orders = BTreeSet::new();
    let mut page = ReferencePage::default();
    for &(cause, input) in inputs {
        if input.is_null()
            && !trades.valuation_positions.contains_key(cause)
            && !trades.margin_effects.contains_key(cause)
        {
            continue;
        }
        if input["op"] == "ADMIT"
            && requires_cash_reservation(&input["payload"]["request"], perpetual)
        {
            funded_orders.insert(id(&input["payload"]["order"])?);
        }
        let input = page.input(facts, cause, input)?;
        let payload = &input["payload"];
        let op = text(&input["op"])?;
        let funded = payload["order"]
            .as_str()
            .is_some_and(|order| funded_orders.contains(order));
        let commands: &[_] = match op {
            "ADMIT" if funded => &[("RESERVE", 2), ("STAGE", 3)],
            "SUBMISSION" if funded && payload["outcome"] == "UNKNOWN" => &[("STAGE", 0)],
            "ACCEPT" | "CANCEL" if funded => &[("STAGE", 0)],
            "TERMINAL" if funded => &[("RELEASE", 0)],
            "FILL" => &[("TRADE", 0)],
            "FUNDING" => &[("ECONOMIC", 0)],
            _ => &[],
        };
        let input_id = text(&input["input_id"])?;
        for &(kind, suffix) in commands {
            expected
                .account
                .push((cause, kind, format!("{input_id}-{suffix}")));
        }
        if op == "SETTLEMENT_MATURITY" && trades.account_payloads.contains_key(cause) {
            expected
                .account
                .push((cause, "SETTLE", format!("{input_id}-0")));
        }
        if trades.valuation_positions.contains_key(cause) {
            expected
                .account
                .push((cause, "VALUATION", format!("{input_id}-0")));
        }
        if let Some(effects) = trades.margin_effects.get(cause) {
            expected.account.extend(effects.iter().map(|effect| {
                (
                    cause,
                    "MARGIN",
                    Components::margin_command_id(input, effect),
                )
            }));
        }
        if matches!(op, "ADMIT" | "FILL" | "TERMINAL") && payload["collateral"]["kind"] == "MARGIN"
        {
            expected.margin.insert(cause);
        }
    }
    Ok(expected)
}

fn verify_fee_prefix(
    cumulative: &mut BigDecimal,
    application: Option<&Value>,
    snapshot: &Value,
    precision: u8,
) -> Result<(), Error> {
    if let Some(application) = application {
        *cumulative +=
            fixed(&application["charges"], precision)? - fixed(&application["rebates"], precision)?;
    }
    if exact(&snapshot["fees"])? != *cumulative {
        return Err(err("RESULT_FINITE_TRADE_FEES"));
    }
    Ok(())
}

fn verify_account(
    result: &Value,
    genesis: &Components,
    initial: &OnlyTimestamp,
    inputs_by_cause: &BTreeMap<&str, &Value>,
    facts: &FactStream<'_>,
    occurrences: &ExpectedOccurrences<'_>,
    fees: &BTreeMap<&str, Value>,
) -> Result<Vec<Value>, Error> {
    let p = genesis.precision;
    let original = boundary(genesis.account.performance(initial))?.record();
    let performance = &result["runtime_performance"];
    same_fields(performance, &original)?;
    let summary = &performance["summary"];
    same_fields(summary, &original["summary"])?;
    let unsigned = boundary(onlyalpha_json::compact_without_root_member(
        performance,
        "id",
    ))?;
    let identity = format!("AP-{}", digest(&unsigned));
    fp(&performance["account_checkpoint"])?;
    let timeline = array(&performance["timeline"])?;
    let first = &original["timeline"][0];
    let last = timeline
        .last()
        .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?;
    let final_snapshot = &result["final_account"];
    if [
        "schema_version",
        "semantic_version",
        "scope",
        "initial_time",
    ]
    .iter()
    .any(|f| performance[*f] != original[*f])
        || performance["id"] != identity
        || result["account_equity_timeline"] != performance["timeline"]
        || timeline.first() != Some(first)
        || last["snapshot"] != *final_snapshot
        || (timeline.len() == 1
            && performance["account_checkpoint"] != original["account_checkpoint"])
        || final_snapshot["status"] != "ACTIVE"
        || exact(&final_snapshot["reserved"])? != 0
        || exact(&final_snapshot["reserved_margin"])? != 0
    {
        return Err(err("RESULT_FINITE_ACCOUNT"));
    }
    let mut trade_sequence = Value::Null;
    let mut expected = occurrences.account.iter().peekable();
    let mut required_margin = occurrences.margin.clone();
    let mut time = first["time"]
        .as_i64()
        .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?;
    let mut quality = BTreeSet::new();
    let mut commands = BTreeSet::new();
    let mut cumulative_fees = exact(&first["snapshot"]["fees"])?;
    let mut page = ReferencePage::default();
    for (index, point) in timeline.iter().enumerate().skip(1) {
        same_fields(point, first)?;
        let provenance = &point["provenance"];
        fields(
            provenance,
            &[
                "kind",
                "command",
                "cause",
                "upstream_cause",
                "source_time",
                "outcome",
            ],
        )?;
        let cause = text(&provenance["upstream_cause"])?;
        let input = inputs_by_cause
            .get(cause)
            .ok_or_else(|| err("RESULT_ACCOUNT_CAUSE"))?;
        let input = page.input(facts, cause, input)?;
        let command = id(&provenance["command"])?;
        let kind = text(&provenance["kind"])?;
        let op = text(&input["op"])?;
        if kind == "MARGIN" && genesis.config["schema_version"] != 3 {
            let fingerprint = command
                .strip_prefix("MACMD-")
                .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_POINT"))?;
            fp(&json!(fingerprint))?;
            let required = occurrences.margin.contains(cause);
            if (!required && op != "MARK") || expected.peek().is_some_and(|next| next.0 == cause) {
                return Err(err("RESULT_FINITE_ACCOUNT_POINT"));
            }
            required_margin.remove(cause);
        } else {
            let (expected_cause, expected_kind, expected_command) = expected
                .next()
                .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_OCCURRENCES"))?;
            if cause != *expected_cause || kind != *expected_kind {
                return Err(err("RESULT_FINITE_ACCOUNT_OCCURRENCES"));
            }
            if command != expected_command.as_str() {
                return Err(err("RESULT_FINITE_ACCOUNT_POINT"));
            }
        }
        fp(&provenance["cause"])?;
        time = time.max(
            input["time"]
                .as_i64()
                .ok_or_else(|| err("RESULT_INPUT_TIME"))?,
        );
        let snapshot = &point["snapshot"];
        verify_account_snapshot(snapshot, &first["snapshot"], p)?;
        quality.extend(flags(&snapshot["flags"])?);
        if kind == "TRADE" {
            trade_sequence = input["runtime_sequence"].clone();
        }
        let application = if kind == "TRADE" {
            Some(
                fees.get(cause)
                    .ok_or_else(|| err("RESULT_FINITE_TRADE_FEES"))?,
            )
        } else {
            None
        };
        verify_fee_prefix(&mut cumulative_fees, application, snapshot, p)?;
        if !commands.insert(command)
            || provenance["outcome"] != "Applied"
            || point["source"] != kind
            || point["sequence"] != index
            || point["account_sequence"] != index
            || snapshot["sequence"] != index
            || snapshot["trade_sequence"] != trade_sequence
            || point["source_time"] != input["time"]
            || provenance["source_time"] != input["time"]
            || point["cause"] != provenance["cause"]
            || point["time"] != time
            || snapshot["time"] != time
            || point["external_cash_flow"] != first["external_cash_flow"]
            || point["external_cash_flow_occurred"] != false
        {
            return Err(err("RESULT_FINITE_ACCOUNT_POINT"));
        }
    }
    if expected.next().is_some() || !required_margin.is_empty() {
        return Err(err("RESULT_FINITE_ACCOUNT_OCCURRENCES"));
    }
    let equity = equity_points_for_hashes(
        facts
            .hashes
            .iter()
            .map(|v| v.as_str().expect("validated input hash").to_owned()),
        performance,
    )?;
    let last_equity = equity
        .last()
        .ok_or_else(|| err("RESULT_ACCOUNT_TIMELINE"))?;
    let initial_equity = fixed(&summary["initial_equity"], p)?;
    let final_equity = fixed(&summary["final_equity"], p)?;
    if equity.iter().any(|point| point["drawdown"].is_null()) {
        quality.insert("NON_POSITIVE_HIGH_WATER_MARK");
    }
    if initial_equity <= 0 {
        quality.insert("ZERO_INITIAL_EQUITY");
    }
    for field in ["return_since_start", "current_drawdown", "maximum_drawdown"] {
        if !summary[field].is_null() {
            fixed(&summary[field], 8)?;
        }
    }
    let current = &summary["current_drawdown"];
    let initial_nav: OnlyDecimal = text(&summary["initial_equity"])?.parse()?;
    let final_nav: OnlyDecimal = text(&summary["final_equity"])?.parse()?;
    let recorded_return: Option<OnlyDecimal> = summary["return_since_start"]
        .as_str()
        .map(str::parse)
        .transpose()?;
    let actual_return = boundary(onlyalpha_account::equity_drawdown(&final_nav, &initial_nav))?;
    if summary["authority"] != "ACCOUNT"
        || summary["drawdown_basis"] != "ACCOUNT_EQUITY"
        || summary["valuation_count"] != timeline.len()
        || summary["quality_flags"] != json!(quality)
        || summary["initial_equity"] != first["snapshot"]["equity"]
        || summary["final_equity"] != final_snapshot["equity"]
        || summary["external_cash_flow"] != original["summary"]["external_cash_flow"]
        || summary["external_cash_flow_occurred"] != false
        || recorded_return != actual_return
        || ["realized_pnl", "unrealized_pnl", "fees"]
            .iter()
            .any(|f| summary[*f] != final_snapshot[*f])
        || fixed(&summary["net_pnl"], p)? != final_equity - initial_equity
        || fixed(&summary["high_water_mark"], p)? != exact(&last_equity["high_water_mark"])?
        || current.is_null() != last_equity["drawdown"].is_null()
        || (!current.is_null() && exact(current)? != exact(&last_equity["drawdown"])?)
    {
        return Err(err("RESULT_FINITE_ACCOUNT_SUMMARY"));
    }
    Ok(equity)
}

fn verify_account_commands(
    result: &Value,
    checkpoint: &Value,
    genesis: &Components,
    inputs_by_cause: &BTreeMap<&str, &Value>,
    facts: &FactStream<'_>,
    trades: &VerifiedTrades<'_>,
) -> Result<(), Error> {
    let account_payloads = &trades.account_payloads;
    let performance = &result["runtime_performance"];
    let commands = boundary(genesis.account.checkpoint_commands(
        checkpoint,
        text(&performance["account_checkpoint"])?,
        &result["final_account"],
    ))?;
    let timeline = array(&performance["timeline"])?;
    if commands.len() + 1 != timeline.len() {
        return Err(err("RESULT_FINITE_ACCOUNT_OCCURRENCES"));
    }
    let mut margin_owner = genesis.margin_owner()?;
    let mut rounding_adjustment = exact(&timeline[0]["snapshot"]["realized_rounding_adjustment"])?;
    let mut page = ReferencePage::default();
    for ((command, receipt), points) in commands.iter().zip(timeline.windows(2)) {
        let before = &points[0]["snapshot"];
        let after = &points[1]["snapshot"];
        let provenance = &points[1]["provenance"];
        let cause = text(&provenance["upstream_cause"])?;
        if provenance["cause"] != *receipt
            || command["cause"] != cause
            || command["command_id"] != provenance["command"]
            || command["op"] != provenance["kind"]
            || command["time"] != provenance["source_time"]
        {
            return Err(err("RESULT_FINITE_ACCOUNT_RECEIPT"));
        }
        let input = page.input(facts, cause, inputs_by_cause[cause])?;
        let payload = &command["payload"];
        let source = &input["payload"];
        let operation = text(&command["op"])?;
        let matches_source = match operation {
            "RESERVE" => account_payloads.get(cause) == Some(payload),
            "STAGE" => {
                let stage = match text(&input["op"])? {
                    "ADMIT" => "SENT_TO_BROKER",
                    "SUBMISSION" => "SUBMIT_UNKNOWN",
                    "ACCEPT" => "BROKER_ACKNOWLEDGED",
                    "CANCEL" => "CANCEL_REQUESTED",
                    _ => return Err(err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE")),
                };
                payload["reservation"] == source["order"] && payload["stage"] == stage
            }
            "RELEASE" => {
                let outcome = if genesis.config["schema_version"] == 3 {
                    &source["broker"]["record"]["kind"]
                } else {
                    &source["outcome"]
                };
                payload["reservation"] == source["order"] && &payload["outcome"] == outcome
            }
            "TRADE" => {
                let expected = account_payloads
                    .get(cause)
                    .and_then(Value::as_object)
                    .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE"))?;
                rounding_adjustment += trades
                    .rounding_deltas
                    .get(cause)
                    .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_ROUNDING"))?;
                if exact(&payload["realized_rounding_adjustment"])? != rounding_adjustment {
                    return Err(err("RESULT_FINITE_ACCOUNT_ROUNDING"));
                }
                if expected.get("position_evidence") != Some(&payload["position_evidence"])
                    || payload["position_evidence"] != after["position_evidence"]
                {
                    return Err(err("RESULT_FINITE_ACCOUNT_POSITION"));
                }
                expected.iter().all(|(key, value)| payload[key] == *value)
                    && exact(&payload["realized_pnl_delta"])?
                        == exact(&after["realized_pnl"])? - exact(&before["realized_pnl"])?
                    && exact(&payload["market_value_delta"])?
                        == exact(&after["market_value"])? - exact(&before["market_value"])?
                    && payload["unrealized_pnl"] == after["unrealized_pnl"]
                    && payload["realized_rounding_adjustment"]
                        == after["realized_rounding_adjustment"]
            }
            "VALUATION" => {
                let position_digest = trades
                    .valuation_positions
                    .get(cause)
                    .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_POSITION"))?;
                let matches_position = if genesis.next_open_model.is_some() {
                    payload["position_ref"]["checkpoint"] == position_digest.as_str()
                } else {
                    hash(&payload["position"]) == *position_digest
                };
                if !matches_position {
                    return Err(err("RESULT_FINITE_ACCOUNT_POSITION"));
                }
                let intent = &payload["intent"];
                let mut expected = if input["op"] == "MARK" {
                    let raw = &source["fact"];
                    let fact = mark_fact(&genesis.config, raw)?;
                    let sequence = &input["runtime_sequence"];
                    json!({"schema_version":1,"valuation":raw["fact_id"],"version":sequence,"economic_version":before["economic_version"],"position_evidence":position_digest,"marks":[{"schema_version":1,"instrument":genesis.config["perpetual"]["instrument"],"mark":raw["value"]["value"],"precision":raw["value"]["precision"],"source_ref":raw["fact_id"],"family":"MARK","version":sequence,"time":nanos(*fact.ts_event())?,"as_of_sequence":sequence}]})
                } else {
                    source.clone()
                };
                expected["time"] = input["time"].clone();
                intent == &expected
                    && intent["economic_version"] == before["economic_version"]
                    && intent["position_evidence"] == position_digest.as_str()
                    && after["position_evidence"] == position_digest.as_str()
            }
            "ECONOMIC" => account_payloads.get(cause) == Some(payload),
            "SETTLE" => {
                account_payloads.get(cause) == Some(payload)
                    && exact(&payload["amount"])?
                        == exact(&after["withdrawable"])? - exact(&before["withdrawable"])?
            }
            "MARGIN" if genesis.config["schema_version"] == 3 => trades
                .margin_effects
                .get(cause)
                .into_iter()
                .flatten()
                .any(|effect| {
                    command["command_id"] == Components::margin_command_id(input, effect)
                        && effect.replay_input() == *payload
                }),
            "MARGIN" => {
                let margin = &payload["command"];
                if margin["time"] != input["time"] {
                    return Err(err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE"));
                }
                let action = text(&margin["action"])?;
                let expected = match (action, text(&input["op"])?) {
                    ("RELEASE_RESERVED", "FILL" | "TERMINAL") => {
                        let state = boundary(margin_owner.snapshot(id(&margin["reservation"])?))?;
                        if state["order"] != source["order"]
                            || (input["op"] == "FILL"
                                && account_payloads.get(cause).is_none_or(|fill| {
                                    fill["terminal_fill"] != true || fill["side"] != "BUY"
                                }))
                        {
                            return Err(err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE"));
                        }
                        Components::derived_margin(
                            input,
                            &state,
                            action,
                            state["unfilled"].clone(),
                            state["reserved"].clone(),
                            json!("0.00"),
                        )
                    }
                    ("RESERVE", "ADMIT") | ("OCCUPY", "FILL") => {
                        source["collateral"]["instruction"].clone()
                    }
                    ("RELEASE_OCCUPIED", "FILL") => {
                        let mut original = margin.clone();
                        original
                            .as_object_mut()
                            .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE"))?
                            .remove("source_fingerprint");
                        if margin["source_fingerprint"] != hash(&original)
                            || margin["source_order"] != source["order"]
                        {
                            return Err(err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE"));
                        }
                        margin.clone()
                    }
                    _ => return Err(err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE")),
                };
                let effect = boundary(margin_owner.apply(&expected))?;
                &effect.replay_input() == payload
                    && command["command_id"]
                        == format!(
                            "MACMD-{}",
                            hash(&json!([input["input_id"], effect.record()["id"]]))
                        )
            }
            _ => false,
        };
        if exact(&after["realized_rounding_adjustment"])? != rounding_adjustment {
            return Err(err("RESULT_FINITE_ACCOUNT_ROUNDING"));
        }
        if !matches_source {
            return Err(err("RESULT_FINITE_ACCOUNT_COMMAND_SOURCE"));
        }
        let cash_delta = match operation {
            "TRADE" => {
                let principal = if genesis.config["schema_version"] == 3 {
                    exact(&payload["realized_pnl_delta"])?
                } else if payload["side"] == "BUY" {
                    -exact(&payload["notional"])?
                } else {
                    exact(&payload["notional"])?
                };
                principal - exact(&payload["charges"])? + exact(&payload["rebates"])?
            }
            "ECONOMIC" => exact(&payload["amount"])?,
            _ => BigDecimal::from(0),
        };
        let economic_change = matches!(operation, "TRADE" | "ECONOMIC" | "MARGIN" | "SETTLE");
        let valuation_version = if operation == "VALUATION" {
            &payload["intent"]["version"]
        } else {
            &before["valuation_version"]
        };
        if exact(&after["cash"])? != exact(&before["cash"])? + cash_delta
            || uint(&before["economic_version"])?.checked_add(u64::from(economic_change))
                != Some(uint(&after["economic_version"])?)
            || &after["valuation_version"] != valuation_version
            || (operation != "TRADE" && after["realized_pnl"] != before["realized_pnl"])
        {
            return Err(err("RESULT_FINITE_ACCOUNT_TRANSITION"));
        }
        if matches!(operation, "TRADE" | "VALUATION") {
            let (market, unrealized) = trades
                .valuations
                .get(cause)
                .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_VALUATION"))?;
            if exact(&after["market_value"])? != *market
                || exact(&after["unrealized_pnl"])? != *unrealized
            {
                return Err(err("RESULT_FINITE_ACCOUNT_VALUATION"));
            }
        } else if ["market_value", "unrealized_pnl", "position_evidence"]
            .iter()
            .any(|field| after[*field] != before[*field])
        {
            return Err(err("RESULT_FINITE_ACCOUNT_VALUATION"));
        }
    }
    Ok(())
}

fn verify_account_snapshot(snapshot: &Value, template: &Value, p: u8) -> Result<(), Error> {
    same_fields(snapshot, template)?;
    for field in [
        "engine",
        "runtime",
        "account",
        "gateway",
        "generation",
        "currency",
        "account_type",
    ] {
        if snapshot[field] != template[field] {
            return Err(err("RESULT_FINITE_ACCOUNT_SCOPE"));
        }
    }
    for field in [
        "reserved_margin",
        "occupied_margin",
        "released_margin",
        "available_margin",
        "cash",
        "reserved",
        "unsettled",
        "trade_available",
        "withdrawable",
        "market_value",
        "equity",
        "fees",
    ] {
        fixed(&snapshot[field], p)?;
    }
    for field in [
        "realized_pnl",
        "unrealized_pnl",
        "realized_rounding_adjustment",
    ] {
        analytical(&snapshot[field], p)?;
    }
    for field in ["economic_version", "valuation_version"] {
        uint(&snapshot[field])?;
    }
    if !snapshot["position_evidence"].is_null() {
        fp(&snapshot["position_evidence"])?;
    }
    let flags = flags(&snapshot["flags"])?;
    if snapshot["status"]
        != if flags.is_empty() {
            "ACTIVE"
        } else {
            "RECONCILING"
        }
        || exact(&snapshot["cash"])? + exact(&snapshot["market_value"])?
            != exact(&snapshot["equity"])?
    {
        return Err(err("RESULT_FINITE_ACCOUNT_SNAPSHOT"));
    }
    let maintenance_unavailable = flags.contains("MAINTENANCE_UNAVAILABLE");
    if maintenance_unavailable {
        if !snapshot["maintenance_required"].is_null() {
            return Err(err("RESULT_FINITE_MAINTENANCE"));
        }
    } else {
        fixed(&snapshot["maintenance_required"], p)?;
    }
    if snapshot["account_type"] == "LINEAR_PERPETUAL" {
        fixed(&snapshot["collateral"], p)?;
        if snapshot["maintenance_status"]
            != if maintenance_unavailable {
                "UNAVAILABLE"
            } else {
                "CURRENT"
            }
        {
            return Err(err("RESULT_FINITE_MAINTENANCE"));
        }
        if !snapshot["maintenance_to_equity"].is_null() {
            fixed(&snapshot["maintenance_to_equity"], 8)?;
        }
        let confirmed = &snapshot["last_confirmed_maintenance"];
        if !confirmed.is_null() {
            fields(confirmed, &["amount", "time", "source_ref"])?;
            fixed(&confirmed["amount"], p)?;
            id(&confirmed["source_ref"])?;
            uint(&confirmed["time"])?;
        }
    }
    Ok(())
}

fn verify_ledgers(
    result: &Value,
    projected: &Components,
    initial: &onlyalpha_strategy_ledger::Manager,
    initial_time: &Value,
) -> Result<Vec<String>, Error> {
    let clusters = projected.config["capitals"]
        .as_object()
        .expect("validated capitals")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    let finals = array(&result["final_ledgers"])?;
    let results = array(&result["cluster_results"])?;
    let timelines = array(&result["cluster_equity_timelines"])?;
    if [finals, results, timelines]
        .iter()
        .any(|rows| rows.len() != clusters.len())
    {
        return Err(err("RESULT_FINITE_LEDGER_SCOPE"));
    }
    let mut expected = BTreeMap::<_, Vec<_>>::new();
    for point in projected.ledger.equity_occurrences() {
        expected
            .entry(text(&point["cluster"])?)
            .or_default()
            .push(point);
    }
    for (index, cluster) in clusters.iter().enumerate() {
        let timeline = &timelines[index];
        fields(timeline, &["cluster", "points"])?;
        let points = array(&timeline["points"])?;
        let initial_snapshot = boundary(initial.snapshot(cluster))?;
        let first = json!({"timeline_sequence":0,"source":"LEDGER_CREATED","time":initial_time,"snapshot":initial_snapshot});
        let final_ledger = &finals[index];
        if timeline["cluster"] != *cluster
            || points.first() != Some(&first)
            || results[index]
                != json!({"cluster":cluster,"revision":projected.config["profiles"][cluster]["revision"],"cluster_performance":{"authority":"STRATEGY_LEDGER","summary":cluster_summary(final_ledger)},"final_ledger":final_ledger})
        {
            return Err(err("RESULT_FINITE_LEDGER_SCOPE"));
        }
        let original = expected.remove(cluster.as_str()).unwrap_or_default();
        if points.len() != original.len() + 1 {
            return Err(err("RESULT_FINITE_LEDGER_OCCURRENCES"));
        }
        for ((ordinal, entry), expected) in points.iter().enumerate().skip(1).zip(original) {
            fields(entry, &["timeline_sequence", "source", "point"])?;
            let point = &entry["point"];
            same_fields(point, expected)?;
            if entry["timeline_sequence"] != ordinal
                || entry["source"] != "LEDGER_OCCURRENCE"
                || ["sequence", "cluster", "time", "cause", "status"]
                    .iter()
                    .any(|key| point[*key] != expected[*key])
            {
                return Err(err("RESULT_FINITE_LEDGER_OCCURRENCES"));
            }
            verify_ledger_snapshot(&point["snapshot"], &expected["snapshot"])?;
        }
        let expected_final = boundary(projected.ledger.snapshot(cluster))?;
        verify_ledger_snapshot(final_ledger, &expected_final)?;
        if final_ledger["flags"] != json!([]) || exact(&final_ledger["reserved"])? != 0 {
            return Err(err("RESULT_FINITE_LEDGER_FINAL"));
        }
    }
    Ok(clusters)
}

fn verify_ledger_snapshot(snapshot: &Value, expected: &Value) -> Result<(), Error> {
    if snapshot == expected {
        return Ok(());
    }
    for (fields, code) in [
        (
            &["realized_rounding_adjustment"][..],
            "RESULT_FINITE_LEDGER_ROUNDING",
        ),
        (&["fees"][..], "RESULT_FINITE_TRADE_FEES"),
        (
            &["simple_return", "daily_return"][..],
            "RESULT_FINITE_LEDGER_RETURN",
        ),
    ] {
        if fields
            .iter()
            .any(|field| snapshot[*field] != expected[*field])
        {
            return Err(err(code));
        }
    }
    Err(err("RESULT_FINITE_LEDGER_SNAPSHOT"))
}

struct OrderOrigin<'a> {
    snapshot: &'a Value,
    admission: &'a Value,
    cluster: &'a str,
    instrument: String,
    quantity_precision: u8,
    sequence: u64,
}

struct VerifiedTrades<'a> {
    admission_check: Result<(), Error>,
    closed_cycles: BTreeMap<String, usize>,
    fees: BTreeMap<&'a str, Value>,
    rounding_deltas: BTreeMap<&'a str, BigDecimal>,
    account_payloads: BTreeMap<String, Value>,
    valuations: BTreeMap<&'a str, (BigDecimal, BigDecimal)>,
    valuation_positions: BTreeMap<&'a str, String>,
    margin_effects: BTreeMap<&'a str, Vec<onlyalpha_margin::Effect>>,
}

fn requires_cash_reservation(request: &Value, perpetual: bool) -> bool {
    if perpetual {
        request["execution_intent"]["position_effect"] == "OPEN"
    } else {
        request["side"] == "BUY"
    }
}

fn verify_orders_and_positions<'a>(
    result: &Value,
    genesis: &mut Components,
    configuration: &Value,
    inputs: &[&Value],
    applied: &[(&'a str, &'a Value)],
    facts: &FactStream<'_>,
    market_cut: Option<&crate::MarketSourceCut>,
) -> Result<VerifiedTrades<'a>, Error> {
    let instruments = array(&configuration["instruments"])?
        .iter()
        .map(|spec| Ok((id(&spec["id"])?, spec)))
        .collect::<Result<BTreeMap<_, _>, Error>>()?;
    let mut fee_owner = crate::components::fee_owner(configuration)?;
    let mut fees = BTreeMap::new();
    let mut rounding_deltas = BTreeMap::new();
    let mut account_payloads = BTreeMap::new();
    let multiplier = genesis.contract_multiplier()?;
    let perpetual = configuration["schema_version"] == 3;
    let orders = array(&result["orders"])?;
    let admissions = inputs
        .iter()
        .copied()
        .filter(|input| input["op"] == "ADMIT");
    if admissions.clone().count() != orders.len() {
        return Err(err("RESULT_FINITE_ORDERS"));
    }
    let mut origins = BTreeMap::new();
    for (order, admission) in orders.iter().zip(admissions) {
        fields(order, &["snapshot", "submission", "creation"])?;
        let snapshot = &order["snapshot"];
        let decoded = OnlyOrderSnapshot::from_record(snapshot)?;
        let payload = &admission["payload"];
        let request = &payload["request"];
        let cluster = id(&admission["cluster"])?;
        let order_id = id(&payload["order"])?;
        let instrument = OnlyInstrumentId::from_record(&request["instrument_id"])?.to_string();
        let spec = instruments
            .get(instrument.as_str())
            .ok_or_else(|| err("RESULT_FINITE_POSITION_SCOPE"))?;
        let quantity_precision = if perpetual {
            checked_admission_request(request)?;
            admission_quantity_precision(spec, request)?
        } else {
            uint(&spec["quantity_precision"])? as u8
        };
        if decoded.to_record() != *snapshot
            || !matches!(
                decoded.status(),
                OnlyOrderStatus::Filled
                    | OnlyOrderStatus::Cancelled
                    | OnlyOrderStatus::Expired
                    | OnlyOrderStatus::Rejected
                    | OnlyOrderStatus::Failed
            )
            || order["submission"] != "RESOLVED"
            || snapshot["runtime_id"]["value"] != configuration["runtime"]
            || snapshot["account_id"]["value"] != configuration["account"]
            || snapshot["cluster_id"]["value"] != cluster
            || snapshot["order_id"]["value"] != order_id
            || snapshot["created_at"]["unix_nanos"] != admission["time"]
            || snapshot["historical_fill_identity_missing"] != false
            || order["creation"]
                != json!({"schema_version":1,"op":"CREATE","cluster_id":cluster,"account_id":configuration["account"],"request":request,"cause":hash(admission)})
            || [
                "request_id",
                "instrument_id",
                "side",
                "offset",
                "order_type",
                "time_in_force",
                "quantity",
                "price",
                "stop_price",
                "expire_time",
                "tags",
                "metadata",
                "execution_intent",
            ]
            .iter()
            .any(|field| snapshot[*field] != request[*field])
        {
            return Err(err("RESULT_FINITE_ORDER"));
        }
        if !perpetual && request["side"] == "BUY" {
            let funding = &payload["fee_contract"]["funding"];
            let amount = nonnegative(&funding["principal_reservation"]["amount"])?
                + nonnegative(&payload["fee_budget"])?;
            account_payloads.insert(
                hash(admission),
                json!({"schema_version":1,"reservation":order_id,"order":order_id,"amount":money(&amount,genesis.precision)?}),
            );
        }
        let origin = OrderOrigin {
            snapshot,
            admission,
            cluster,
            instrument,
            quantity_precision,
            sequence: uint(&admission["runtime_sequence"])?,
        };
        if origins.insert(order_id, origin).is_some() {
            return Err(err("RESULT_FINITE_ORDER"));
        }
    }
    for input in inputs.iter().copied().filter(|input| {
        matches!(
            input["op"].as_str(),
            Some("SUBMISSION" | "ACCEPT" | "CANCEL" | "TERMINAL" | "FILL")
        )
    }) {
        let order = id(&input["payload"]["order"])?;
        let origin = origins
            .get(order)
            .ok_or_else(|| err("RESULT_FINITE_ORDER"))?;
        if input["cluster"] != origin.cluster
            || input["revision"] != origin.admission["revision"]
            || uint(&input["runtime_sequence"])? <= origin.sequence
        {
            return Err(err("RESULT_FINITE_ORDER"));
        }
    }
    let mut trade_ids = BTreeSet::new();
    let mut valuations = BTreeMap::new();
    let mut valuation_positions = BTreeMap::new();
    let mut fill_marks = BTreeMap::<(&str, &str), BigDecimal>::new();
    let mut latest_mark = None;
    let mut latest_mark_fact = None;
    let mut margin = perpetual.then(|| genesis.margin_owner()).transpose()?;
    let mut margin_effects = BTreeMap::<_, Vec<_>>::new();
    let mut settlement = genesis.settlement_owner()?;
    let mut last_fill_event = BTreeMap::new();
    let mut applied = applied.iter().copied().peekable();
    // Admission uses the owners' live reservations and maintenance state at each prefix.
    let replay_admissions = perpetual
        || configuration["profiles"]
            .as_object()
            .expect("validated profiles")
            .values()
            .any(|profile| {
                profile["rules"]
                    .as_array()
                    .is_some_and(|rules| !rules.is_empty())
            });
    // 复演与订单核算共用此次重开的只读原件。独立经济状态仍从初值重建，
    // 所有输入（含重复交付）按原顺序推进到最后一次准入，错误仍在对账后报告。
    let mut admission_check = Ok(());
    let mut prefix = None;
    if replay_admissions && let Some(last) = inputs.iter().rposition(|input| input["op"] == "ADMIT")
    {
        admission_check = genesis.transcript_genesis().and_then(|mut state| {
            state.enable_minute_marks()?;
            prefix = Some((last, state));
            Ok(())
        });
    }
    for (index, (fingerprint, row)) in facts.hashes.iter().zip(facts.rows()?).enumerate() {
        let row = row?;
        if let Some((last, state)) = &mut prefix {
            let original = &row["input"];
            admission_check = if facts.pages.is_some()
                && matches!(original["op"].as_str(), Some("MARK" | "INDEX"))
            {
                // 首轮已逐条重算原文摘要、核对冻结来源与应用时间。本轮从独立
                // 经济前缀重新判定新旧及重复，不能复用实际运行时的推进结论。
                state
                    .reference_update(original, market_cut)
                    .and_then(|checked| state.perpetual_operation(original, Some(checked)))
                    .map(|_| ())
            } else {
                state.apply_operation(original)
            };
            if index == *last || admission_check.is_err() {
                prefix = None;
            }
        }
        let Some(&(cause, input)) = applied.peek() else {
            continue;
        };
        if fingerprint != cause {
            continue;
        }
        applied.next();
        let payload = &input["payload"];
        match text(&row["input"]["op"])? {
            "ADMIT" => {
                let order = id(&payload["order"])?;
                let origin = &origins[order];
                let request = &payload["request"];
                let funded = requires_cash_reservation(request, perpetual);
                genesis.create_order(input, order)?;
                if let Some(owner) = &mut margin {
                    if funded {
                        boundary(genesis.position.admit_new_risk())?;
                    }
                    let notional = nonnegative(&request["price"]["value"])?
                        * nonnegative(&request["quantity"]["value"])?
                        * &multiplier;
                    let snapshot = boundary(genesis.order.get(origin.cluster, order))?;
                    let contract = Fees::new(configuration, uint(&input["day_index"])?)?.contract(
                        &snapshot,
                        uint(&input["time"])?,
                        &notional,
                    )?;
                    genesis.bind_order_fee(input, order, &contract)?;
                    if funded {
                        let collateral =
                            genesis.perpetual_collateral(input, request, None, &notional, owner)?;
                        let effect = boundary(owner.apply(&collateral["instruction"]))?;
                        margin_effects.entry(cause).or_default().push(effect);
                        let amount = exact(&contract["funding"]["fee_reservation"]["amount"])?;
                        account_payloads.insert(cause.into(), json!({"schema_version":1,"reservation":order,"order":order,"amount":money(&amount,genesis.precision)?}));
                    }
                    std::sync::Arc::make_mut(&mut genesis.meta)["orders"][order] = json!({"request":request,"instrument":origin.instrument,"cluster":input["cluster"],"revision":input["revision"]});
                    let mut admission = input.clone();
                    admission["payload"]["schema_version"] = json!(1);
                    genesis.admit_settlement_order(
                        &mut settlement,
                        &admission,
                        &origin.instrument,
                        origin.quantity_precision,
                    )?;
                } else {
                    genesis.bind_order_fee(input, order, &payload["fee_contract"])?;
                    genesis.admit_settlement_order(
                        &mut settlement,
                        input,
                        &origin.instrument,
                        origin.quantity_precision,
                    )?;
                }
                genesis.begin_order_submission(input, order)?;
                if boundary(genesis.ledger.snapshot(origin.cluster))?["lifecycle"] == "CREATED" {
                    let activate =
                        genesis.ledger_command(input, "ACTIVATE", json!({"schema_version":1}), 0);
                    genesis.ledger_apply(&activate)?;
                }
                if !funded {
                    genesis.reserve_position(input, &origin.instrument)?;
                    genesis.stage_position(input, "SENT_TO_BROKER", 3)?;
                } else {
                    let reserve = genesis.ledger_command(
                        input,
                        "RESERVE",
                        account_payloads[cause].clone(),
                        2,
                    );
                    genesis.ledger_apply(&reserve)?;
                    let stage = genesis.ledger_command(input, "STAGE", json!({"schema_version":1,"reservation":payload["order"],"stage":"SENT_TO_BROKER"}), 3);
                    genesis.ledger_apply(&stage)?;
                }
                continue;
            }
            op @ ("ACCEPT" | "CANCEL" | "TERMINAL" | "SUBMISSION") => {
                let order = id(&payload["order"])?;
                let origin = origins
                    .get(order)
                    .ok_or_else(|| err("RESULT_FINITE_ORDER"))?;
                let funded =
                    requires_cash_reservation(&origin.admission["payload"]["request"], perpetual);
                if !perpetual && matches!(op, "ACCEPT" | "TERMINAL") {
                    Components::require_fill_model_source(
                        &origin.admission["payload"]["settlement_fill_contract"],
                        input,
                    )?;
                }
                match op {
                    "SUBMISSION" => genesis.apply_order_submission(input)?,
                    "CANCEL" => genesis.apply_order_cancel(input)?,
                    _ if perpetual => {
                        let snapshot = genesis.perpetual_broker_order(input)?.to_record();
                        let broker = &payload["broker"]["record"];
                        genesis.apply_native_order_fact(input, order, broker)?;
                        if op == "TERMINAL" {
                            match broker["kind"].as_str() {
                                Some("CANCELLED" | "EXPIRED") => {
                                    let terminal = &broker["payload"];
                                    let cutoff = uint(&broker["ts_event"])?;
                                    if last_fill_event
                                        .get(order)
                                        .is_some_and(|time| *time > cutoff)
                                        || nonnegative(&terminal["filled"])?
                                            != nonnegative(&snapshot["filled_quantity"]["value"])?
                                        || nonnegative(&terminal["filled_quote"])?
                                            != nonnegative(&snapshot["cumulative_price_quantity"])?
                                    {
                                        return Err(err("RESULT_FINITE_BROKER_TERMINAL"));
                                    }
                                }
                                Some("REJECTED")
                                    if nonnegative(&snapshot["filled_quantity"]["value"])? != 0 =>
                                {
                                    return Err(err("RESULT_FINITE_BROKER_TERMINAL"));
                                }
                                _ => {}
                            }
                        }
                    }
                    "ACCEPT" => genesis.apply_spot_order_accept(input, order)?,
                    _ => genesis.apply_order_terminal(input, order)?,
                }
                if !funded {
                    match op {
                        "ACCEPT" => genesis.stage_position(input, "BROKER_ACKNOWLEDGED", 0)?,
                        "CANCEL" | "TERMINAL" => {
                            genesis.release_position(input, op == "TERMINAL")?
                        }
                        _ if payload["outcome"] == "UNKNOWN" => {
                            boundary(genesis.position.reservation(order))?;
                        }
                        _ => {}
                    }
                } else if op == "TERMINAL" {
                    let outcome = if perpetual {
                        &payload["broker"]["record"]["kind"]
                    } else {
                        &payload["outcome"]
                    };
                    let release = genesis.ledger_command(
                        input,
                        "RELEASE",
                        json!({"schema_version":1,"reservation":order,"outcome":outcome}),
                        0,
                    );
                    genesis.ledger_apply(&release)?;
                } else if let Some(stage) = match op {
                    "ACCEPT" => Some("BROKER_ACKNOWLEDGED"),
                    "CANCEL" => Some("CANCEL_REQUESTED"),
                    "SUBMISSION" if payload["outcome"] == "UNKNOWN" => Some("SUBMIT_UNKNOWN"),
                    _ => None,
                } {
                    let stage = genesis.ledger_command(
                        input,
                        "STAGE",
                        json!({"schema_version":1,"reservation":order,"stage":stage}),
                        0,
                    );
                    genesis.ledger_apply(&stage)?;
                }
                if op == "TERMINAL"
                    && funded
                    && let Some(owner) = &mut margin
                {
                    let state = owner
                        .snapshots()
                        .into_iter()
                        .find(|state| state["order"] == order)
                        .ok_or_else(|| err("EXECUTION_MARGIN_NOT_ADMITTED"))?;
                    let command = Components::derived_margin(
                        input,
                        &state,
                        "RELEASE_RESERVED",
                        state["unfilled"].clone(),
                        state["reserved"].clone(),
                        json!("0.00"),
                    );
                    margin_effects
                        .entry(cause)
                        .or_default()
                        .push(boundary(owner.apply(&command))?);
                }
                continue;
            }
            "SETTLEMENT_MATURITY" => {
                let (effect, instrument) = Components::settlement_effect(&mut settlement, input)?;
                if let Some(payload) = genesis.settle_position(input, &effect, &instrument)? {
                    let command = genesis.ledger_command(input, "SETTLEMENT", payload, 0);
                    genesis.ledger_apply(&command)?;
                }
                if exact(&effect["cash_amount"])? != 0 {
                    account_payloads.insert(cause.into(), json!({"schema_version":1,"instruction":effect["id"],"source_trade":effect["trade"],"amount":effect["cash_amount"]}));
                }
                continue;
            }
            "FUNDING" => {
                let cut = market_cut.ok_or_else(|| err("RESULT_FINITE_MARKET_FACT"))?;
                let effect = boundary(genesis.position.funding(
                    cut,
                    &json!({"schema_version":1,"mark":payload["mark_fact_id"],"funding":payload["fact"]["fact_id"]}),
                ))?;
                let flow = effect.record();
                let command = genesis.ledger_command(input, "FUNDING", Value::Null, 0);
                if boundary(
                    std::sync::Arc::make_mut(&mut genesis.ledger).apply_funding(&command, &effect),
                )?
                .status
                    != onlyalpha_strategy_ledger::Status::Applied
                {
                    return Err(err("RESULT_FINITE_LEDGER_OCCURRENCES"));
                }
                account_payloads.insert(cause.into(), json!({"schema_version":1,"kind":"FUNDING","instrument":flow["instrument"],"cashflow":flow["cashflow"],"source_fact":flow["source_fact"],"amount":flow["amount"],"funding_source":effect.reference(),"trade_lineage":effect.account_lineage()}));
                continue;
            }
            "INDEX" => continue,
            "MARK" | "VALUATION" => {
                let input = &row["input"];
                let payload = &input["payload"];
                let exposure = genesis.position.current_exposure();
                let accounts = array(&exposure["accounts"])?;
                let mut marks = BTreeMap::new();
                if input["op"] == "MARK" {
                    let raw = &payload["fact"];
                    let economic_ns = if facts.pages.is_some() {
                        // 已核对分钟原件的时间、零修订及整窗顺序。applied 已排除重复交付。
                        // 独立订单核算的每个剩余 MARK 均为下一次估值。
                        genesis.record_perpetual_mark(raw, true)?;
                        uint(&input["time"])?
                    } else {
                        let fact = mark_fact(configuration, raw)?;
                        let advances =
                            genesis.mark_advances_current(&fact, latest_mark_fact.as_ref())?;
                        genesis.record_perpetual_mark(raw, advances)?;
                        if !advances {
                            continue;
                        }
                        let economic_ns = nanos(*fact.ts_event())?;
                        latest_mark_fact = Some(fact);
                        economic_ns
                    };
                    let mark = &raw["value"]["value"];
                    latest_mark = Some(mark.clone());
                    if !genesis.mark_can_value_positions(raw, economic_ns, accounts)? {
                        continue;
                    }
                    let owner = margin.as_mut().expect("native Margin");
                    let effects = genesis.mark_margin_effects(input, owner)?;
                    if !effects.is_empty() {
                        margin_effects.insert(cause, effects);
                    }
                    if accounts.is_empty() {
                        continue;
                    }
                    marks.insert(
                        id(&configuration["perpetual"]["instrument"])?,
                        nonnegative(mark)?,
                    );
                } else {
                    for mark in array(&payload["marks"])? {
                        if marks
                            .insert(id(&mark["instrument"])?, nonnegative(&mark["mark"])?)
                            .is_some()
                        {
                            return Err(err("RESULT_FINITE_ACCOUNT_VALUATION"));
                        }
                    }
                }
                if marks.len() != accounts.len() || marks.values().any(|mark| mark == 0) {
                    return Err(err("RESULT_FINITE_ACCOUNT_VALUATION"));
                }
                let mut books = Vec::with_capacity(accounts.len());
                for row in accounts {
                    let mark = marks
                        .get(text(&row["instrument"])?)
                        .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_VALUATION"))?;
                    books.push((&row["snapshot"], mark));
                }
                valuations.insert(
                    cause,
                    position_value(books.into_iter(), &multiplier, genesis.precision, perpetual)?,
                );
                let ledger_valuation = if input["op"] == "MARK" {
                    json!({"valuation":payload["fact"]["fact_id"],"version":input["runtime_sequence"],"marks":[{"instrument":configuration["perpetual"]["instrument"],"mark":payload["fact"]["value"]["value"]}]})
                } else {
                    payload.clone()
                };
                genesis.value_ledgers(input, &ledger_valuation, &exposure)?;
                valuation_positions
                    .insert(cause, boundary(genesis.position.checkpoint_fingerprint())?);
                for ((_, instrument), mark) in &mut fill_marks {
                    *mark = marks[instrument].clone();
                }
                continue;
            }
            "FILL" => {}
            _ => return Err(err("RESULT_FINITE_FACT")),
        }
        let order = id(&payload["order"])?;
        let origin = origins
            .get(order)
            .ok_or_else(|| err("RESULT_FINITE_ORDER_TRADE"))?;
        let request = &origin.admission["payload"]["request"];
        let funded = requires_cash_reservation(request, perpetual);
        let native = perpetual.then_some(&payload["broker"]["record"]["payload"]["fill"]);
        let (quantity, price, trade) = if let Some(fill) = native {
            (
                &fill["quantity"]["value"],
                &fill["price"]["value"],
                &fill["trade_id"]["value"],
            )
        } else {
            (&payload["quantity"], &payload["price"], &payload["trade"])
        };
        let quantity = exact(quantity)?;
        let price = exact(price)?;
        let trade = id(trade)?;
        let sequence = uint(&input["runtime_sequence"])?;
        if !trade_ids.insert(trade) {
            return Err(err("RESULT_FINITE_ORDER_TRADE"));
        }
        validate_fill_price(request, &price, &quantity)?;
        let application = if let Some(native) = native {
            let event = uint(&payload["broker"]["record"]["ts_event"])?;
            last_fill_event
                .entry(order)
                .and_modify(|last: &mut u64| *last = (*last).max(event))
                .or_insert(event);
            let snapshot = genesis.perpetual_broker_order(input)?;
            let before = snapshot.to_record();
            let day = uint(&origin.admission["day_index"])?;
            let effective = fill_day(day, uint(&origin.admission["time"])?, native)?;
            let assessment = Fees::new(configuration, effective)?.fill(
                &snapshot,
                day,
                native,
                &exact(&before["filled_quantity"]["value"])?,
                &exact(&before["cumulative_price_quantity"])?,
            )?;
            boundary(fee_owner.apply(&assessment))?
        } else {
            boundary(fee_owner.apply_admitted_target(&payload["fees"]))?
        }
        .record();
        let fee = fee_application_entry(&application, origin.cluster, order, trade)?;
        if native.is_none() && fee["fee_instruction"] != payload["fees"]["instruction"] {
            return Err(err("RESULT_FINITE_TRADE_FEES"));
        }
        let fill_notional = &price * &quantity;
        let gross = &fill_notional * &multiplier;
        let (notional, venue_trade, cash_withdrawable, bucket) = if let Some(native) = native {
            (
                money(
                    &gross.with_scale_round(
                        i64::from(genesis.precision),
                        bigdecimal::RoundingMode::HalfEven,
                    ),
                    genesis.precision,
                )?,
                &native["venue_trade_id"]["value"],
                true,
                "SETTLED",
            )
        } else {
            let settlement = &payload["settlement"];
            let day = text(&input["trading_day"])?;
            let schedule = boundary(onlyalpha_settlement::resolve_schedule(
                &settlement["calendar"],
                &settlement["policy"],
                day,
            ))?;
            if ["asset_booked", "cash_booked", "cash_trade_available"]
                .iter()
                .any(|key| schedule[key] != day)
            {
                return Err(err("RESULT_FINITE_SETTLEMENT"));
            }
            let unsettled =
                origin.snapshot["side"] == "BUY" && schedule["asset_trade_available"] != day;
            (
                settled_money(
                    settlement,
                    "gross_notional",
                    &gross,
                    &configuration["currency"],
                    genesis.precision,
                )?,
                &payload["venue_trade"],
                schedule["cash_withdrawable"] == day,
                if unsettled { "UNSETTLED" } else { "SETTLED" },
            )
        };
        let snapshot = if perpetual {
            genesis.apply_native_order_fact(input, order, &payload["broker"]["record"])?
        } else {
            Components::require_fill_model_source(
                &origin.admission["payload"]["settlement_fill_contract"],
                input,
            )?;
            genesis.apply_spot_order_fill(input, order)?
        };
        let terminal = snapshot["status"] == "FILLED";
        let instrument = origin.instrument.as_str();
        let collateral = match (&margin, native) {
            (Some(owner), Some(native)) => {
                Some(genesis.perpetual_collateral(input, request, Some(native), &gross, owner)?)
            }
            _ => None,
        };
        let before_allocation = match genesis.position.cluster(origin.cluster, instrument) {
            Ok(snapshot) => Some(snapshot),
            Err(e) if e.0 == "POSITION_ALLOCATION_NOT_FOUND" => None,
            Err(e) => return Err(Error(e.0)),
        };
        let ledger_before = allocation_before(before_allocation.as_ref(), genesis.precision)?;
        let before_cost = exact(&ledger_before["cost"])?;
        let command =
            genesis.position_trade_command(input, instrument, request, &fee, bucket, terminal)?;
        let fact = genesis.position_apply(&command)?;
        let position = boundary(genesis.position.account(instrument))?;
        let allocation = boundary(genesis.position.cluster(origin.cluster, instrument))?;
        let cost_delta = exact(&allocation["cost"])? - before_cost;
        let realized = exact(&fact["realized_pnl"])?;
        rounding_deltas.insert(
            cause,
            onlyalpha_strategy_ledger::realized_rounding_delta(
                perpetual,
                origin.snapshot["side"] == "BUY",
                &cost_delta,
                &exact(&json!(notional))?,
                &realized,
            ),
        );
        let mut expanded;
        let settlement_input = if let Some(collateral) = collateral {
            let broker = genesis.validate_perpetual_broker_input(input)?;
            let source = genesis.perpetual_fill_settlement(
                input,
                &genesis.relation(input)?,
                &broker,
                &gross,
            )?;
            expanded = input.clone();
            expanded["payload"] = json!({"schema_version":1,"order":order,"trade":trade,"settlement":source,"collateral":collateral});
            &expanded
        } else {
            input
        };
        let instruction = genesis.settlement_instruction(
            settlement_input,
            &command["payload"],
            &json!({"notional":notional,"rebates":fee["rebates"],"realized_pnl_delta":money(&realized,genesis.precision)?}),
            &position,
            &allocation,
        )?;
        boundary(settlement.register(&instruction))?;
        if let Some(owner) = &mut margin {
            std::sync::Arc::make_mut(&mut genesis.meta)["settlement_authority"] =
                settlement.checkpoint();
            let effects = margin_effects.entry(cause).or_default();
            if funded {
                let command = &settlement_input["payload"]["collateral"]["instruction"];
                effects.push(boundary(owner.apply(command))?);
                if terminal {
                    let state = boundary(owner.snapshot(id(&command["reservation"])?))?;
                    let release = Components::derived_margin(
                        input,
                        &state,
                        "RELEASE_RESERVED",
                        state["unfilled"].clone(),
                        state["reserved"].clone(),
                        json!("0.00"),
                    );
                    effects.push(boundary(owner.apply(&release))?);
                }
            } else {
                effects.extend(genesis.close_margin_effects(settlement_input, owner)?);
            }
            effects.extend(genesis.mark_margin_effects(input, owner)?);
        }
        let mark = if perpetual {
            latest_mark
                .as_ref()
                .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_VALUATION"))?
        } else {
            &payload["valuation"]["mark"]
        };
        let mark = nonnegative(mark)?;
        if mark == 0 {
            return Err(err("RESULT_FINITE_ACCOUNT_VALUATION"));
        }
        let ledger_after = allocation_witness(&allocation, genesis.precision)?;
        let ledger_trade = genesis.ledger_command(input,"TRADE",json!({"schema_version":1,"trade":trade,"execution":format!("ETX-{cause}"),"venue_trade":venue_trade,"order":order,"fee_instruction":fee["fee_instruction"],"source_sequence":sequence,"side":origin.snapshot["side"],"instrument":instrument,"notional":notional,"charges":fee["charges"],"rebates":fee["rebates"],"reservation":funded.then_some(order),"terminal_fill":terminal,"before":ledger_before,"after":ledger_after,"allocation_evidence":hash(&allocation),"mark":mark.normalized().to_plain_string(),"multiplier":multiplier.normalized().to_plain_string()}),0);
        if perpetual {
            let evidence = boundary(genesis.position.trade_evidence(trade))?;
            if boundary(
                std::sync::Arc::make_mut(&mut genesis.ledger)
                    .apply_position_trade(&ledger_trade, &evidence),
            )?
            .status
                != onlyalpha_strategy_ledger::Status::Applied
            {
                return Err(err("RESULT_FINITE_LEDGER_OCCURRENCES"));
            }
        } else {
            genesis.ledger_apply(&ledger_trade)?;
        }
        fill_marks.insert((origin.cluster, instrument), mark);
        // Execution TRADE rounds each spot allocation, unlike account-wide VALUATION.
        let exposure = genesis.position.current_exposure();
        let mut books = Vec::new();
        for row in array(&exposure["allocations"])? {
            let key = (text(&row["cluster"])?, text(&row["instrument"])?);
            let mark = fill_marks
                .get(&key)
                .ok_or_else(|| err("RESULT_FINITE_ACCOUNT_VALUATION"))?;
            books.push((&row["snapshot"], mark));
        }
        valuations.insert(
            cause,
            position_value(books.into_iter(), &multiplier, genesis.precision, perpetual)?,
        );
        let mut account_payload = json!({"trade":trade,"execution":format!("ETX-{cause}"),"venue_trade":venue_trade,"order":order,"sequence":sequence,"side":origin.snapshot["side"],"notional":notional,"fee_instruction":fee["fee_instruction"],"charges":fee["charges"],"rebates":fee["rebates"],"realized_pnl_delta":exact_record(&realized,genesis.precision),"position_evidence":hash(&position),"reservation":funded.then_some(order),"terminal_fill":terminal,"cash_withdrawable":cash_withdrawable});
        if perpetual {
            account_payload["trade_evidence"] = command["payload"]["trade_evidence"].clone();
        }
        account_payloads.insert(cause.into(), account_payload);
        fees.insert(cause, fee);
    }
    for (order, origin) in &origins {
        let snapshot = boundary(genesis.order.get(origin.cluster, order))?;
        if snapshot.to_record() != *origin.snapshot
            || boundary(genesis.order.submission(origin.cluster, order))? != "RESOLVED"
        {
            return Err(err("RESULT_FINITE_ORDER_SNAPSHOT"));
        }
    }
    let exposure = genesis.position.current_exposure();
    for (name, owner) in [
        ("final_positions", "accounts"),
        ("final_allocations", "allocations"),
    ] {
        let actual = array(&result[name])?;
        let expected = array(&exposure[owner])?;
        if actual.len() != expected.len() {
            return Err(err("RESULT_FINITE_POSITIONS"));
        }
        for (actual, expected) in actual.iter().zip(expected) {
            same_fields(actual, expected)?;
            if actual["instrument"] != expected["instrument"]
                || actual["cluster"] != expected["cluster"]
            {
                return Err(err("RESULT_FINITE_POSITION_SCOPE"));
            }
            for (field, code) in [
                ("cost", "RESULT_FINITE_POSITION_COST"),
                ("average", "RESULT_FINITE_POSITION_AVERAGE"),
            ] {
                if actual["snapshot"][field] != expected["snapshot"][field] {
                    return Err(err(code));
                }
            }
            if actual != expected {
                return Err(err("RESULT_FINITE_POSITION_SNAPSHOT"));
            }
        }
    }
    let mut closed_cycles: BTreeMap<_, _> = configuration["capitals"]
        .as_object()
        .expect("validated capitals")
        .keys()
        .map(|cluster| (cluster.clone(), 0usize))
        .collect();
    for allocation in array(&exposure["allocations"])? {
        let cluster = text(&allocation["cluster"])?;
        let book = &allocation["snapshot"];
        let closed = uint(&book["cycle"])? - u64::from(book["status"] == "OPEN");
        *closed_cycles.get_mut(cluster).expect("validated cluster") += closed as usize;
    }
    Ok(VerifiedTrades {
        admission_check,
        closed_cycles,
        fees,
        rounding_deltas,
        account_payloads,
        valuations,
        valuation_positions,
        margin_effects,
    })
}

fn position_value<'a>(
    books: impl Iterator<Item = (&'a Value, &'a BigDecimal)>,
    multiplier: &BigDecimal,
    precision: u8,
    perpetual: bool,
) -> Result<(BigDecimal, BigDecimal), Error> {
    let round = |value: BigDecimal| {
        value.with_scale_round(i64::from(precision), bigdecimal::RoundingMode::HalfEven)
    };
    let mut market = BigDecimal::from(0);
    let mut cost = BigDecimal::from(0);
    for (book, mark) in books {
        let gross = exact(&book["quantity"])? * mark * multiplier;
        let basis = exact(&book["cost"])? * multiplier;
        if perpetual && book["position_side"] == "SHORT" {
            market -= gross;
            cost -= basis;
        } else {
            market += if perpetual { gross } else { round(gross) };
            cost += basis;
        }
    }
    let unrealized = &market - cost;
    if perpetual {
        market = round(unrealized.clone());
    }
    Ok((market, unrealized))
}
