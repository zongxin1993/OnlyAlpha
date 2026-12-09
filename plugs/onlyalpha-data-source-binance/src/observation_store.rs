//! 按单一采集及原工件绑定原子提交并读回正式历史页。
use crate::{
    reference_capture::{original_sha256, read_json},
    usdm_reference_history::{Family, normalize_page, request_parameters, window_end},
    wire::{RESPONSE_JSON_LIMITS, native_interval},
};
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyReferencePriceFact};
use onlyalpha_wasm_host::{
    Error, Result,
    io::{Method, Receipt, Routes, TransportRequest},
    source_plugin::{
        OperationRequest, SourceObservation, SourceRaw, SourceRecorder,
        UsdmReferenceHistoryBinding, UsdmReferenceHistoryEvidence,
        types::{
            Fact, FactLineage, Identity, PriceKind, ReferencePrice, UsdmHistoryKind,
            UsdmHistoryRequest,
        },
    },
};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

#[cfg(test)]
#[path = "tests/observation_store_tests.rs"]
mod tests;

fn evidence() -> Error {
    Error::GuestError {
        code: "BINANCE_HISTORY_EVIDENCE_UNAVAILABLE".into(),
        message: String::new(),
    }
}

/// 已从正式历史页重算的参考价及其原始行与采集时钟。
pub struct VerifiedUsdmReferenceRow {
    pub raw: String,
    pub fact: OnlyReferencePriceFact,
    pub request_started_at_ns: i64,
    pub received_at_ns: i64,
}

impl VerifiedUsdmReferenceRow {
    /// 返回现有 `OnlyMarketSourceCut` 接受的原行与规范事实记录。
    pub fn source_cut_row(&self) -> serde_json::Value {
        serde_json::json!({
            "raw": self.raw,
            "raw_sha256": original_sha256(self.raw.as_bytes()),
            "facts": [self.fact.to_record()],
        })
    }
}

pub struct FileHistoryRecorder {
    directory: PathBuf,
    capture: String,
    artifact: String,
    identity: Identity,
    operation: OperationRequest,
    routes: Routes,
    byte_limit: usize,
    page_limit: u32,
    next: u64,
    committed: Vec<Receipt>,
    _lock: File,
    poisoned: bool,
    baseline: Option<(Receipt, Box<Self>)>,
    reference_history: Option<UsdmReferenceHistoryBinding>,
    reference_history_read_only: bool,
}
impl FileHistoryRecorder {
    /// 调用方分别提供原捕获身份、已核工件摘要及本次安装的冻结选择器。
    pub fn open(
        directory: &Path,
        capture: &str,
        artifact: &str,
        identity: Identity,
        operation: OperationRequest,
        routes: Routes,
        byte_limit: usize,
        page_limit: u32,
    ) -> Result<Self> {
        if capture.is_empty()
            || !capture
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
            || !onlyalpha_wasm_host::is_valid_sha256_hex(artifact)
            || byte_limit == 0
            || page_limit == 0
            || !matches!(
                operation,
                OperationRequest::History(_)
                    | OperationRequest::UsdmHistory(_)
                    | OperationRequest::SpotReferencePrice(_)
                    | OperationRequest::SpotFacts(_)
                    | OperationRequest::SpotTradeHistory(_)
                    | OperationRequest::SpotTradeSuffix(_)
                    | OperationRequest::SpotTradeStream(_)
                    | OperationRequest::StreamBars(_)
            )
        {
            return Err(evidence());
        }
        let target = directory.join(capture);
        fs::create_dir_all(&target).map_err(|_| evidence())?;
        File::open(directory)
            .and_then(|d| d.sync_all())
            .map_err(|_| evidence())?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(target.join(".lock"))
            .map_err(|_| evidence())?;
        lock.try_lock().map_err(|_| evidence())?;
        let mut recorder = Self {
            directory: target,
            capture: capture.into(),
            artifact: artifact.into(),
            identity,
            operation,
            routes,
            byte_limit,
            page_limit,
            next: 1,
            committed: vec![],
            _lock: lock,
            poisoned: false,
            baseline: None,
            reference_history: None,
            reference_history_read_only: false,
        };
        let mut positions = Vec::new();
        for entry in fs::read_dir(&recorder.directory).map_err(|_| evidence())? {
            let entry = entry.map_err(|_| evidence())?;
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(evidence)?;
            if matches!(name, ".lock" | ".pending") {
                continue;
            }
            let (sequence, hash) = name.split_once('-').ok_or_else(evidence)?;
            if positions.len() >= page_limit as usize
                || !entry.file_type().map_err(|_| evidence())?.is_file()
                || !onlyalpha_wasm_host::is_valid_sha256_hex(hash)
            {
                return Err(evidence());
            }
            positions.push(Receipt {
                sequence: sequence.parse().map_err(|_| evidence())?,
                sha256: hash.into(),
            });
        }
        positions.sort_by_key(|r| r.sequence);
        for receipt in positions {
            if receipt.sequence != recorder.next {
                return Err(evidence());
            };
            recorder.load(&receipt)?;
            recorder.committed.push(receipt);
            recorder.next += 1
        }
        Ok(recorder)
    }
    /// 仅从调用方明确选择的原捕获读取当前冻结的成交基线。
    pub fn with_trade_baseline(mut self, prior: Self, receipt: Receipt) -> Result<Self> {
        use onlyalpha_wasm_host::source_plugin::types::TradeBaseline;
        let OperationRequest::SpotTradeStream(s) = &self.operation else {
            return Err(evidence());
        };
        let expected = match &s.baseline {
            TradeBaseline::Recorded(b) => &b.evidence,
            TradeBaseline::ProvenEmpty(r) => r,
            _ => return Err(evidence()),
        };
        if expected != &receipt
            || prior.artifact != self.artifact
            || prior.identity != self.identity
        {
            return Err(evidence());
        }
        prior.read_committed(&receipt)?;
        self.baseline = Some((receipt, Box::new(prior)));
        Ok(self)
    }

    /// 用调用方独立核验的目录绑定复核或写入正式 USD-M MARK／INDEX 捕获。
    pub fn with_usdm_reference_history(
        mut self,
        binding: UsdmReferenceHistoryBinding,
    ) -> Result<Self> {
        let OperationRequest::UsdmHistory(history) = &self.operation else {
            return Err(evidence());
        };
        if self.identity.source_id != "BINANCE_USDM"
            || self.identity.market != "USD_M"
            || self.identity.venue != "BINANCE"
            || self.reference_history.is_some()
        {
            return Err(evidence());
        }
        binding.verify_request(history)?;
        self.reference_history = Some(binding);
        for receipt in &self.committed {
            self.reference_history_proof(&self.load(receipt)?)?;
        }
        self.reference_history_read_only = !self.committed.is_empty();
        Ok(self)
    }

    fn reference_history_proof<'a>(
        &self,
        row: &'a SourceObservation,
    ) -> Result<&'a UsdmReferenceHistoryEvidence> {
        let binding = self.reference_history.as_ref().ok_or_else(evidence)?;
        row.usdm_reference_history
            .as_ref()
            .filter(|proof| proof.exchange_info_sha256 == binding.exchange_info_sha256())
            .ok_or_else(evidence)
    }

    /// 从已绑定目录的捕获读回完整窗口。回执须由调用方从原冻结清单提供，
    /// 顺序与内容均须匹配，读回过程不调用传输。
    pub fn read_usdm_reference_history(
        &self,
        receipts: &[Receipt],
    ) -> Result<Vec<VerifiedUsdmReferenceRow>> {
        self.verify_receipts(&self.operation, receipts)?;
        let OperationRequest::UsdmHistory(history) = &self.operation else {
            return Err(evidence());
        };
        let family = reference_family(history.kind).ok_or_else(evidence)?;
        let mut rows = Vec::new();
        self.verify_usdm_reference_pages(history, family, receipts, Some(&mut rows))?;
        Ok(rows)
    }

    fn verify_usdm_reference_pages(
        &self,
        history: &UsdmHistoryRequest,
        family: Family,
        receipts: &[Receipt],
        mut rows: Option<&mut Vec<VerifiedUsdmReferenceRow>>,
    ) -> Result<()> {
        let (_, path, _) = family.endpoint();
        let instrument = history.instrument.id.parse().map_err(|_| evidence())?;
        let mut cursor = history.start_ms;
        let mut page_capacity = None;
        let mut bytes = 0_usize;
        for receipt in receipts {
            let row = self.load(receipt)?;
            let proof = self.reference_history_proof(&row)?;
            let (TransportRequest::Http(http), SourceRaw::Http(response)) =
                (&row.request, &row.raw)
            else {
                return Err(evidence());
            };
            bytes = bytes
                .checked_add(response.bytes.len())
                .filter(|total| *total <= RESPONSE_JSON_LIMITS.max_input_bytes)
                .ok_or_else(evidence)?;
            let limit = http
                .parameters()
                .iter()
                .find(|(key, _)| key == "limit")
                .and_then(|(_, value)| value.parse::<usize>().ok())
                .ok_or_else(evidence)?;
            let expected = request_parameters(
                family,
                &history.instrument.raw_symbol,
                cursor,
                history.end_ms,
                limit,
            )
            .map_err(|_| evidence())?;
            if page_capacity
                .replace(limit)
                .is_some_and(|prior| prior != limit)
                || http.method() != Method::Get
                || http.route().path != path
                || http.route().credential.is_some()
                || !http.body().is_empty()
                || http.parameters().len() != expected.len()
                || !expected
                    .iter()
                    .all(|param| http.parameters().contains(param))
                || row.value.stream_id != "rest"
                || row.value.event_type != path
                || row.value.event_ns.is_some()
                || row.value.provider_event_id.is_some()
                || row.value.provider_sequence.is_some()
                || response.status != 200
                || !reference_history_times(history, proof, response.received_at_ns)
            {
                return Err(evidence());
            }
            let page_end = window_end(cursor, history.end_ms, limit).map_err(|_| evidence())?;
            let page = normalize_page(
                &response.bytes,
                family,
                &instrument,
                &history.data_version,
                cursor,
                page_end,
                limit,
                response.received_at_ns,
            )
            .map_err(|_| evidence())?;
            let request_started_at_ns = proof.request_started_at_ns;
            if row
                .value
                .facts
                .into_iter()
                .ne(page.facts.iter().map(|fact| reference_fact(family, fact)))
            {
                return Err(evidence());
            }
            cursor = page.next_ms;
            if let Some(rows) = rows.as_deref_mut() {
                rows.extend(
                    page.originals
                        .into_iter()
                        .zip(page.facts)
                        .map(|(original, fact)| VerifiedUsdmReferenceRow {
                            raw: original.get().to_owned(),
                            fact,
                            request_started_at_ns,
                            received_at_ns: response.received_at_ns,
                        }),
                );
            }
        }
        if cursor != history.end_ms {
            return Err(evidence());
        }
        Ok(())
    }

    fn verify_receipts(&self, operation: &OperationRequest, receipts: &[Receipt]) -> Result<()> {
        if self.poisoned
            || operation != &self.operation
            || receipts.is_empty()
            || receipts != self.committed
        {
            return Err(evidence());
        }
        Ok(())
    }

    fn bound(&self, row: &SourceObservation) -> Result<()> {
        if row.capture != self.capture
            || row.artifact != self.artifact
            || row.operation != self.operation
            || row.identity != self.identity
        {
            return Err(evidence());
        }
        Ok(())
    }
    fn path(&self, r: &Receipt) -> Result<PathBuf> {
        if r.sequence == 0
            || r.sequence > u64::from(self.page_limit)
            || !onlyalpha_wasm_host::is_valid_sha256_hex(&r.sha256)
        {
            return Err(evidence());
        }
        Ok(self
            .directory
            .join(format!("{:016}-{}", r.sequence, r.sha256)))
    }
    fn read_committed(&self, receipt: &Receipt) -> Result<SourceObservation> {
        let index = receipt
            .sequence
            .checked_sub(1)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(evidence)?;
        if self.poisoned || self.committed.get(index) != Some(receipt) {
            return Err(evidence());
        }
        self.load(receipt)
    }
    fn load(&self, r: &Receipt) -> Result<SourceObservation> {
        let mut bytes = Vec::new();
        File::open(self.path(r)?)
            .map_err(|_| evidence())?
            .take(self.byte_limit.saturating_add(1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| evidence())?;
        if bytes.len() > self.byte_limit || original_sha256(&bytes) != r.sha256 {
            return Err(evidence());
        }
        let row = SourceObservation::decode(&bytes, &self.routes, self.byte_limit)?;
        self.bound(&row)?;
        Ok(row)
    }
}

fn reference_family(kind: UsdmHistoryKind) -> Option<Family> {
    match kind {
        UsdmHistoryKind::Mark => Some(Family::Mark),
        UsdmHistoryKind::Index => Some(Family::Index),
        UsdmHistoryKind::Contract | UsdmHistoryKind::Funding => None,
    }
}

fn reference_history_times(
    history: &UsdmHistoryRequest,
    proof: &UsdmReferenceHistoryEvidence,
    received_at_ns: i64,
) -> bool {
    i128::from(history.end_ms) * 1_000_000 <= i128::from(proof.request_started_at_ns)
        && proof.request_started_at_ns <= received_at_ns
}

fn reference_fact(family: Family, fact: &OnlyReferencePriceFact) -> Fact {
    Fact::ReferencePrice(ReferencePrice {
        instrument: fact.instrument_id().to_string(),
        kind: match family {
            Family::Mark => PriceKind::Mark,
            Family::Index => PriceKind::Index,
        },
        value: (fact.value().value().to_string(), fact.value().precision()),
        event_at: fact.ts_event().to_string(),
        initialized_at: fact.ts_init().to_string(),
        lineage: FactLineage {
            fact_id: fact.fact_id().clone(),
            source: fact.source().clone(),
            source_sequence: fact.source_sequence().to_string(),
            data_version: fact.data_version().clone(),
            revision: fact.revision().to_string(),
            evidence_id: fact.provider_evidence_id().clone(),
            source_sha256: fact.source_record_hash().clone(),
        },
    })
}

impl SourceRecorder for FileHistoryRecorder {
    fn capture_id(&self) -> &str {
        &self.capture
    }
    fn append(&mut self, row: &SourceObservation) -> Result<Receipt> {
        if self.poisoned || self.reference_history_read_only {
            return Err(evidence());
        }
        self.bound(row)?;
        if let OperationRequest::UsdmHistory(history) = &self.operation
            && reference_family(history.kind).is_some()
        {
            let proof = self.reference_history_proof(row)?;
            let (TransportRequest::Http(request), SourceRaw::Http(response)) =
                (&row.request, &row.raw)
            else {
                return Err(evidence());
            };
            let start_ms = request
                .parameters()
                .iter()
                .find(|(key, _)| key == "startTime")
                .and_then(|(_, value)| value.parse::<i64>().ok())
                .ok_or_else(evidence)?;
            if start_ms < history.start_ms
                || (start_ms == history.start_ms) != self.committed.is_empty()
            {
                return Err(evidence());
            }
            if !row.value.facts.is_empty()
                && !reference_history_times(history, proof, response.received_at_ns)
            {
                return Err(evidence());
            }
        } else if row.usdm_reference_history.is_some() {
            return Err(evidence());
        }
        let bytes = row.encode(self.byte_limit)?;
        let r = Receipt {
            sequence: self.next,
            sha256: original_sha256(&bytes),
        };
        let path = self.path(&r)?;
        let staging = self.directory.join(".pending");
        match fs::remove_file(&staging) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(evidence()),
        }
        let mut f = File::create_new(&staging).map_err(|_| evidence())?;
        f.write_all(&bytes)
            .and_then(|()| f.sync_all())
            .map_err(|_| evidence())?;
        self.poisoned = true;
        fs::hard_link(&staging, &path).map_err(|_| evidence())?;
        fs::remove_file(&staging)
            .and_then(|()| File::open(&self.directory)?.sync_all())
            .map_err(|_| evidence())?;
        self.next += 1;
        self.poisoned = false;
        self.committed.push(r.clone());
        Ok(r)
    }
    fn read_confirmed(&mut self, r: &Receipt) -> Result<SourceObservation> {
        if self.poisoned {
            return Err(evidence());
        }
        if let Some((expected, store)) = &self.baseline
            && expected == r
        {
            return store.read_committed(r);
        }
        self.read_committed(r)
    }
    fn finish(&mut self, op: &OperationRequest, receipts: &[Receipt]) -> Result<()> {
        self.verify_receipts(op, receipts)?;
        if let OperationRequest::UsdmHistory(history) = op
            && let Some(family) = reference_family(history.kind)
        {
            self.verify_usdm_reference_pages(history, family, receipts, None)?;
            self.reference_history_read_only = true;
            return Ok(());
        }
        if matches!(
            op,
            OperationRequest::SpotTradeHistory(_) | OperationRequest::SpotTradeSuffix(_)
        ) {
            return self.finish_trades(op, receipts);
        }
        if let OperationRequest::SpotReferencePrice(asset) = op {
            let [r] = receipts else {
                return Err(evidence());
            };
            let row = self.load(r)?;
            let (TransportRequest::Http(h), SourceRaw::Http(v)) = (&row.request, &row.raw) else {
                return Err(evidence());
            };
            if r.sequence != 1
                || h.route().path != "/api/v3/referencePrice"
                || h.parameters() != [("symbol".to_owned(), asset.raw_symbol.clone())]
                || v.status != 200
                || row.value.facts.len() != 1
            {
                return Err(evidence());
            }
            return Ok(());
        }
        let (asset, start, end, stride, path, key, interval, funding) = match op {
            OperationRequest::History(h) => {
                let (i, stride) = native_interval(h.minutes).map_err(|_| evidence())?;
                (
                    &h.instrument,
                    h.start_ms,
                    h.end_ms,
                    stride,
                    "/api/v3/klines",
                    "symbol",
                    Some(i),
                    false,
                )
            }
            OperationRequest::UsdmHistory(h) => {
                let (path, key) = match h.kind {
                    UsdmHistoryKind::Contract => ("/fapi/v1/klines", "symbol"),
                    UsdmHistoryKind::Funding => ("/fapi/v1/fundingRate", "symbol"),
                    UsdmHistoryKind::Index | UsdmHistoryKind::Mark => return Err(evidence()),
                };
                let funding = matches!(h.kind, UsdmHistoryKind::Funding);
                (
                    &h.instrument,
                    h.start_ms,
                    h.end_ms,
                    if funding { 1 } else { 60_000 },
                    path,
                    key,
                    (!funding).then_some("1m"),
                    funding,
                )
            }
            _ => return Err(evidence()),
        };
        let mut cursor = start;
        for (i, r) in receipts.iter().enumerate() {
            if r.sequence != 1 + i as u64 {
                return Err(evidence());
            }
            let row = self.load(r)?;
            let (TransportRequest::Http(http), SourceRaw::Http(reply)) = (&row.request, &row.raw)
            else {
                return Err(evidence());
            };
            let param = |name: &str| {
                http.parameters()
                    .iter()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.as_str())
            };
            let limit = param("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| *n > 0)
                .ok_or_else(evidence)?;
            if reply.status != 200
                || http.route().path != path
                || param(key) != Some(asset.raw_symbol.as_str())
                || param("interval") != interval
                || param("startTime") != Some(cursor.to_string().as_str())
                || param("endTime") != Some((end - 1).to_string().as_str())
            {
                return Err(evidence());
            }
            let json = read_json(&reply.bytes).map_err(|_| evidence())?;
            let rows = json
                .as_array()
                .filter(|v| v.len() <= limit)
                .ok_or_else(evidence)?;
            for v in rows {
                let open = if funding {
                    if v["symbol"] != asset.raw_symbol {
                        return Err(evidence());
                    };
                    v["fundingTime"].as_i64()
                } else {
                    v[0].as_i64()
                };
                let open = open
                    .filter(|n| (cursor..end).contains(n))
                    .ok_or_else(evidence)?;
                cursor = open.checked_add(stride).ok_or_else(evidence)?;
            }
            if (rows.len() < limit || cursor >= end) != (i + 1 == receipts.len()) {
                return Err(evidence());
            }
        }
        Ok(())
    }
    fn confirm_stream_ready(
        &mut self,
        op: &OperationRequest,
        receipts: &[Receipt],
        checkpoint: Option<i64>,
    ) -> Result<()> {
        if self.poisoned
            || op != &self.operation
            || receipts.is_empty()
            || !self.committed.ends_with(receipts)
        {
            return Err(evidence());
        }
        match op {
            OperationRequest::StreamBars((h, _)) => {
                let (_, stride) = native_interval(h.minutes).map_err(|_| evidence())?;
                let mut next = None;
                let mut end = None;
                let mut frame = false;
                for r in receipts {
                    let row = self.load(r)?;
                    match (&row.request, &row.raw) {
                        (TransportRequest::Http(req), SourceRaw::Http(reply))
                            if !frame
                                && req.route().path == "/api/v3/klines"
                                && reply.status == 200 =>
                        {
                            let param = |key: &str| {
                                req.parameters()
                                    .iter()
                                    .find(|(k, _)| k == key)
                                    .map(|(_, v)| v.as_str())
                            };
                            let start = param("startTime")
                                .and_then(|s| s.parse::<i64>().ok())
                                .ok_or_else(evidence)?;
                            let stop = param("endTime")
                                .and_then(|s| s.parse::<i64>().ok())
                                .and_then(|n| n.checked_add(1))
                                .ok_or_else(evidence)?;
                            if param("symbol") != Some(h.instrument.raw_symbol.as_str())
                                || next.is_some_and(|n| n != start)
                                || end.is_some_and(|n| n != stop)
                            {
                                return Err(evidence());
                            }
                            end = Some(stop);
                            next = Some(start);
                            let raw = read_json(&reply.bytes).map_err(|_| evidence())?;
                            for v in raw.as_array().ok_or_else(evidence)? {
                                if next != v[0].as_i64() {
                                    return Err(evidence());
                                }
                                next = next.and_then(|n| n.checked_add(stride));
                            }
                        }
                        (TransportRequest::Receive { .. }, SourceRaw::Frame(f))
                            if end.is_some() && next == end =>
                        {
                            let v = read_json(&f.bytes).map_err(|_| evidence())?;
                            frame |= (v.get("result").is_some_and(|v| v.is_null()) && v["id"] == 1)
                                || (v["e"] == "kline" && v["s"] == h.instrument.raw_symbol)
                        }
                        _ => return Err(evidence()),
                    }
                }
                if !frame || end.is_none() || next != end || checkpoint.is_some() {
                    return Err(evidence());
                }
                Ok(())
            }
            OperationRequest::SpotTradeStream(t) => {
                self.confirm_trade_stream(t, &self.committed, checkpoint)
            }
            _ => Err(evidence()),
        }
    }
}

impl FileHistoryRecorder {
    fn finish_trades(&self, op: &OperationRequest, receipts: &[Receipt]) -> Result<()> {
        let (symbol, window, mut cursor, last) = match op {
            OperationRequest::SpotTradeHistory(h) => (
                &h.instrument.raw_symbol,
                Some(h.start_ms..h.end_ms),
                None,
                None,
            ),
            OperationRequest::SpotTradeSuffix(s) => (
                &s.instrument.raw_symbol,
                None,
                Some(s.first_id),
                Some(s.last_id),
            ),
            _ => return Err(evidence()),
        };
        let mut previous_ms = None;
        for (i, r) in receipts.iter().enumerate() {
            if r.sequence != i as u64 + 1 {
                return Err(evidence());
            }
            let row = self.load(r)?;
            let (TransportRequest::Http(req), SourceRaw::Http(reply)) = (&row.request, &row.raw)
            else {
                return Err(evidence());
            };
            let param = |key: &str| {
                req.parameters()
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| v.as_str())
            };
            if reply.status != 200 || param("symbol") != Some(symbol.as_str()) {
                return Err(evidence());
            }
            let limit = param("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| (1..=1000).contains(n))
                .ok_or_else(evidence)?;
            let doc = read_json(&reply.bytes).map_err(|_| evidence())?;
            let rows = doc
                .as_array()
                .filter(|v| v.len() <= limit)
                .ok_or_else(evidence)?;
            let complete = if let Some(start) = cursor {
                if req.route().path != "/api/v3/historicalTrades"
                    || param("fromId") != Some(start.to_string().as_str())
                {
                    return Err(evidence());
                }
                let mut crossed = false;
                for v in rows {
                    let id = v["id"]
                        .as_i64()
                        .filter(|id| Some(*id) == cursor)
                        .ok_or_else(evidence)?;
                    let ms = v["time"]
                        .as_i64()
                        .filter(|ms| *ms >= 0)
                        .ok_or_else(evidence)?;
                    if window.is_some() && previous_ms.is_some_and(|n| n > ms)
                        || last.is_some_and(|n| id > n)
                    {
                        return Err(evidence());
                    }
                    previous_ms = Some(ms);
                    crossed |= window.as_ref().is_some_and(|w| ms >= w.end) || Some(id) == last;
                    cursor = id.checked_add(1);
                }
                crossed || (window.is_some() && rows.len() < limit)
            } else {
                let w = window.as_ref().filter(|_| i == 0).ok_or_else(evidence)?;
                if req.route().path != "/api/v3/aggTrades"
                    || param("startTime") != Some(w.start.to_string().as_str())
                    || param("endTime") != Some((w.end - 1).to_string().as_str())
                    || limit != 1
                {
                    return Err(evidence());
                }
                if let [locator] = rows.as_slice() {
                    cursor = Some(
                        locator["f"]
                            .as_i64()
                            .filter(|n| *n >= 0)
                            .ok_or_else(evidence)?,
                    );
                }
                rows.is_empty()
            };
            if complete != (i + 1 == receipts.len()) {
                return Err(evidence());
            }
        }
        Ok(())
    }
    fn confirm_trade_stream(
        &self,
        t: &onlyalpha_wasm_host::source_plugin::types::SpotTradeStream,
        receipts: &[Receipt],
        checkpoint: Option<i64>,
    ) -> Result<()> {
        use onlyalpha_wasm_host::source_plugin::types::TradeBaseline;
        // 宿主在开始操作时已用前次捕获的完整原件核对 baseline。此处重读本次 Ready 前缀。
        let mut cut = match &t.baseline {
            TradeBaseline::Recorded(r) => {
                Some(r.tick.trade_id.parse::<i64>().map_err(|_| evidence())?)
            }
            _ => None,
        };
        let mut baseline = !matches!(t.baseline, TradeBaseline::Required);
        let mut subscription = false;
        for (i, r) in receipts.iter().enumerate() {
            if i == 0 && r.sequence != 1 {
                return Err(evidence());
            }
            let row = self.load(r)?;
            match (&row.request, &row.raw) {
                (TransportRequest::Http(req), SourceRaw::Http(v)) if v.status == 200 => {
                    let s = req
                        .parameters()
                        .iter()
                        .find(|(k, _)| k == "symbol")
                        .map(|(_, v)| v);
                    if s != Some(&t.instrument.raw_symbol) {
                        return Err(evidence());
                    }
                    match req.route().path.as_str() {
                        "/api/v3/trades" if !baseline => {
                            let limit = req
                                .parameters()
                                .iter()
                                .find(|(k, _)| k == "limit")
                                .and_then(|(_, v)| {
                                    v.parse::<usize>()
                                        .ok()
                                        .filter(|n| n.to_string() == *v && (1..=1000).contains(n))
                                })
                                .ok_or_else(evidence)?;
                            let raw = read_json(&v.bytes).map_err(|_| evidence())?;
                            let trades = raw
                                .as_array()
                                .filter(|a| a.len() <= limit && a.len() == row.value.facts.len())
                                .ok_or_else(evidence)?;
                            if req.parameters().len()!=2 || trades.iter().zip(&row.value.facts).any(|(raw,f)| !matches!(f,Fact::Trade(t) if raw["id"].as_i64().is_some_and(|n|n.to_string()==t.trade_id))) {return Err(evidence());}
                            baseline = true;
                        }
                        "/api/v3/historicalTrades" if baseline => {}
                        _ => return Err(evidence()),
                    }
                }
                (TransportRequest::Receive { .. }, SourceRaw::Frame(f)) => {
                    let v = read_json(&f.bytes).map_err(|_| evidence())?;
                    subscription = (v.get("result").is_some_and(|v| v.is_null()) && v["id"] == 1)
                        || !row.value.facts.is_empty()
                        || row.value.provider_sequence.is_some();
                    if !subscription {
                        return Err(evidence());
                    }
                }
                _ => return Err(evidence()),
            }
            for fact in &row.value.facts {
                let Fact::Trade(tick) = fact else {
                    return Err(evidence());
                };
                let id = tick.trade_id.parse::<i64>().map_err(|_| evidence())?;
                if tick.instrument != t.instrument.id
                    || cut.is_some_and(|n| n.checked_add(1) != Some(id))
                {
                    return Err(evidence());
                }
                cut = Some(id);
            }
        }
        if !baseline || !subscription || cut != checkpoint {
            return Err(evidence());
        }
        Ok(())
    }
}
