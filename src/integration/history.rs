//! The optional online History world belongs to the immutable source publication.
//! Its approved replay supplies the exact HTTP requests and retained official responses.
use super::{Error, FrozenInstallation, Result, canonical, file_error, frozen::retain, read};
use crate::{
    admission::AuthenticatedSubject,
    storage::{protected_files::ProtectedDirectory, sha256_hex},
};
use onlyalpha_json::{Value, json};
use onlyalpha_wasm_host::{
    ResourceBudget, WasmPluginManager,
    frozen_source::{FrozenObject, FrozenOutput, FrozenRequest},
    io::{IoClock, Receipt, Response, Routes},
    source_plugin::{
        HistoryDeployment, OperationRequest, OperationResult, RecordedHttpExchange,
        RecordedHttpTransport, SourceObservation, SourceOutput, SourceRaw, SourceRecorder,
        SourceVerifierInstallation, SourceVerifierWorld, WasmSourceSession, types::MarketHistory,
    },
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const HISTORY_WORLD: &str = "onlyalpha:provider/data-source-provider@1.0.0";
const MAX_RECORD: usize = 2 * 1024 * 1024;

fn field<'a>(record: &'a Value, key: &str) -> Result<&'a str> {
    record[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Corrupt)
}
impl FrozenInstallation {
    pub(super) fn verify_history_artifacts(&self) -> Result<()> {
        for (role, name) in [
            ("history", "history.wasm"),
            ("lookup", "lookup.wasm"),
            ("reference", "reference.wasm"),
        ] {
            self.artifact(role, name)?;
        }
        Ok(())
    }

    fn history_session(&self, profile: &Value) -> Result<WasmSourceSession> {
        let desc = &self.policy["descriptor"];
        let history = &desc["history"];
        if history["world"] != HISTORY_WORLD {
            return Err(Error::MissingEvidence);
        }
        let deployment =
            HistoryDeployment::from_record(&history["deployment"]).map_err(|_| Error::Corrupt)?;
        let i = &deployment.profile.identity;
        if deployment.declaration.plugin_id != field(desc, "plugin_id")?
            || deployment.declaration.version != field(desc, "version")?
            || i.source_id != field(profile, "source_id")?
            || i.environment != field(profile, "environment")?
            || i.market != field(profile, "market")?
            || i.provider != field(profile, "provider")?
            || i.venue != field(profile, "venue")?
        {
            return Err(Error::Conflict);
        }
        let (execution, pin) = self.artifact("history", "history.wasm")?;
        let (lookup, lp) = self.artifact("lookup", "lookup.wasm")?;
        let (reference, rp) = self.artifact("reference", "reference.wasm")?;
        let manager =
            WasmPluginManager::new(ResourceBudget::default()).map_err(|_| Error::Unavailable)?;
        deployment
            .install(
                &manager,
                &execution,
                pin,
                &[
                    SourceVerifierInstallation {
                        world: SourceVerifierWorld::Lookup,
                        bytes: &lookup,
                        artifact_sha256: lp,
                    },
                    SourceVerifierInstallation {
                        world: SourceVerifierWorld::Reference,
                        bytes: &reference,
                        artifact_sha256: rp,
                    },
                ],
            )
            .map_err(|_| Error::MissingEvidence)
    }

    pub(super) fn verify_history(&self, config: &Value, profile: &Value) -> Result<Value> {
        if &self.policy["descriptor"]["history"]["source_configuration"] != config {
            return Err(Error::Conflict);
        }
        let online = self.history_session(profile)?;
        let config = &self.policy["descriptor"]["history"]["capture"]["configuration"];
        let frozen = self.session(config)?;
        let replay = frozen.profile();
        let identity = &online.profile().identity;
        if replay["source_id"] != identity.source_id
            || replay["environment"] != identity.environment
            || replay["market"] != identity.market
            || replay["venue"] != identity.venue
            || replay["provider"] != identity.provider
            || replay["normalizer"] != online.profile().normalizer
        {
            return Err(Error::Conflict);
        }
        Ok(replay.clone())
    }

    pub(crate) fn authorize_history(
        &self,
        subject: &AuthenticatedSubject,
        request: &FrozenRequest,
    ) -> Result<()> {
        let capture = &self.policy["descriptor"]["history"]["capture"];
        if !self.policy["history_readers"]
            .as_array()
            .is_some_and(|grants| {
                grants.contains(&json!({"subject":subject.id(),"instrument":request.instrument}))
            })
        {
            return Err(Error::Denied);
        }
        if capture["instrument"] != request.instrument
            || capture["minutes"] != request.minutes
            || capture["start_ms"] != request.start_ms
            || capture["end_ms"] != request.end_ms
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    /// On observation the original receipts are reopened without creating a recorder or a provider operation.
    pub(crate) async fn history(
        &self,
        record: &Value,
        request: &FrozenRequest,
        capture_id: &str,
        observed: bool,
    ) -> Result<(FrozenOutput, FrozenObject)> {
        let history = &record["installation"]["descriptor"]["history"];
        let capture = &history["capture"];
        let config = &capture["configuration"];
        let mut objects = if observed {
            self.original_objects(config)?
        } else {
            self.objects(config, &capture["files"])?
        };
        let verifier = self.session(config)?;
        if verifier.profile() != &record["installation"]["history_profile"] {
            return Err(Error::Corrupt);
        }
        let output = verifier
            .read(request, &objects)
            .map_err(|_| Error::Conflict)?;
        let scope = &record["installation"]["history_profile"]["frozen_scope"];
        if output.provenance["objects"] != config["objects"]
            || scope
                .as_object()
                .ok_or(Error::Corrupt)?
                .iter()
                .any(|(key, value)| output.provenance.get(key) != Some(value))
        {
            return Err(Error::Corrupt);
        }
        let primary = field(&output.provenance, "primary_object_role")?;
        let pages = capture["pages"]
            .as_array()
            .filter(|p| p.len() >= 2 && p.len() <= 256)
            .ok_or(Error::Corrupt)?;
        // The lookup page and all history pages are part of the immutable, exact capture.
        let proof = pages
            .iter()
            .skip(1)
            .map(|page| {
                let obj = objects
                    .iter()
                    .find(|o| page["role"] == o.role)
                    .ok_or(Error::MissingEvidence)?;
                Ok((page.clone(), obj.sha256.clone()))
            })
            .collect::<Result<Vec<_>>>()?;
        let receipts_root = self.capture_directory("history-observations", !observed)?;
        let dir = if observed {
            receipts_root.open_dir(capture_id)
        } else {
            receipts_root.ensure_dir(capture_id)
        }
        .map_err(file_error)?;
        let deployment =
            HistoryDeployment::from_record(&history["deployment"]).map_err(|_| Error::Corrupt)?;
        let routes = Routes::new(deployment.routes).map_err(|_| Error::Corrupt)?;
        let mut recorder = HistoryRecorder {
            directory: dir,
            capture: capture_id.into(),
            routes,
            artifact: field(&self.policy["descriptor"]["artifacts"], "history")?.to_owned(),
            pages: proof,
            receipts: vec![],
        };
        if observed {
            let observations = recorder.reopen()?;
            let mut bars = Vec::new();
            for row in observations {
                let OperationRequest::History(q) = &row.operation else {
                    return Err(Error::Corrupt);
                };
                if row.identity != deployment.profile.identity
                    || q.instrument.id != request.instrument
                    || q.instrument.raw_symbol != field(capture, "selector")?
                    || q.minutes != request.minutes
                    || q.start_ms != request.start_ms
                    || q.end_ms != request.end_ms
                {
                    return Err(Error::Corrupt);
                }
                bars.extend(row.history_bars().map_err(|_| Error::Corrupt)?);
            }
            if bars != output.bars {
                return Err(Error::Corrupt);
            }
        } else {
            let mut session = self.history_session(&record["installation"]["profile"])?;
            let mut exchanges = Vec::new();
            for page in pages {
                let obj = objects
                    .iter()
                    .find(|o| page["role"] == o.role)
                    .ok_or(Error::MissingEvidence)?;
                exchanges.push(RecordedHttpExchange {
                    route: field(page, "route")?.into(),
                    host: field(page, "host")?.into(),
                    port: page["port"]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or(Error::Corrupt)?,
                    path: field(page, "path")?.into(),
                    query: field(page, "query")?.into(),
                    sha256: obj.sha256.clone(),
                    response: Response {
                        status: page["status"]
                            .as_u64()
                            .and_then(|n| u16::try_from(n).ok())
                            .ok_or(Error::Corrupt)?,
                        received_at_ns: page["received_at_ns"].as_i64().ok_or(Error::Corrupt)?,
                        retry_after_ms: None,
                        bytes: obj.bytes.clone(),
                    },
                });
            }
            let mut transport =
                RecordedHttpTransport::new(exchanges).map_err(|_| Error::Corrupt)?;
            let clock = Clock(Instant::now());
            let instrument = {
                let mut op = session
                    .start(
                        OperationRequest::Instruments(vec![
                            field(capture, "selector")?.to_string(),
                        ]),
                        &mut transport,
                        &clock,
                        None,
                    )
                    .map_err(|_| Error::Corrupt)?;
                match op.next().await.map_err(|_| Error::Corrupt)? {
                    SourceOutput::Finished(OperationResult::Instruments(mut rows))
                        if rows.len() == 1 && rows[0].id == request.instrument =>
                    {
                        rows.remove(0)
                    }
                    _ => return Err(Error::Corrupt),
                }
            };
            let query = MarketHistory {
                instrument,
                minutes: request.minutes,
                start_ms: request.start_ms,
                end_ms: request.end_ms,
            };
            let bars = session
                .read_history(query, &mut transport, &clock, &mut recorder)
                .await
                .map_err(|_| Error::Corrupt)?;
            transport.require_consumed().map_err(|_| Error::Corrupt)?;
            if bars != output.bars {
                return Err(Error::Corrupt);
            }
        }
        let index = objects
            .iter()
            .position(|o| o.role == primary)
            .ok_or(Error::Corrupt)?;
        Ok((output, objects.swap_remove(index)))
    }
}

struct Clock(Instant);
impl IoClock for Clock {
    fn monotonic_ns(&self) -> u64 {
        self.0.elapsed().as_nanos().try_into().unwrap_or(u64::MAX)
    }
    fn received_at_ns(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|n| i64::try_from(n.as_nanos()).ok())
            .unwrap_or(-1)
    }
    async fn until(&self, deadline: u64) {
        tokio::time::sleep(Duration::from_nanos(
            deadline.saturating_sub(self.monotonic_ns()),
        ))
        .await;
    }
}

// Durable per-page read receipts belong to the WIT recorder. Whole-scope success belongs to the Market Data Seal.
struct HistoryRecorder {
    directory: ProtectedDirectory,
    capture: String,
    artifact: String,
    routes: Routes,
    pages: Vec<(Value, String)>,
    receipts: Vec<Receipt>,
}
fn evidence() -> onlyalpha_wasm_host::Error {
    onlyalpha_wasm_host::Error::InvalidGuestOutput("history observation evidence".into())
}
impl HistoryRecorder {
    fn checked(&self, receipt: &Receipt) -> Result<SourceObservation> {
        let index = usize::try_from(receipt.sequence)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .ok_or(Error::Corrupt)?;
        let (page, pin) = self.pages.get(index).ok_or(Error::Corrupt)?;
        let name = format!("page-{}", receipt.sequence);
        let bytes = read(&self.directory, &name, MAX_RECORD)?;
        if sha256_hex(&bytes) != receipt.sha256 {
            return Err(Error::Corrupt);
        }
        let row = SourceObservation::decode(&bytes, &self.routes, MAX_RECORD)
            .map_err(|_| Error::Corrupt)?;
        let (onlyalpha_wasm_host::io::TransportRequest::Http(http), SourceRaw::Http(response)) =
            (&row.request, &row.raw)
        else {
            return Err(Error::Corrupt);
        };
        if row.capture != self.capture
            || row.artifact != self.artifact
            || page["route"] != http.route().key
            || page["host"] != http.route().host
            || page["port"] != http.route().port
            || page["path"] != http.route().path
            || page["query"] != http.query()
            || page["status"] != response.status
            || page["received_at_ns"] != response.received_at_ns
            || sha256_hex(&response.bytes) != *pin
        {
            return Err(Error::Corrupt);
        }
        Ok(row)
    }
    fn reopen(&self) -> Result<Vec<SourceObservation>> {
        let bytes = read(&self.directory, "complete.json", 65536)?;
        let manifest = onlyalpha_json::parse_record(&bytes, 65536).map_err(|_| Error::Corrupt)?;
        let pins = manifest["pages"]
            .as_array()
            .filter(|p| p.len() == self.pages.len())
            .ok_or(Error::Corrupt)?;
        if manifest["capture"] != self.capture {
            return Err(Error::Corrupt);
        }
        pins.iter()
            .enumerate()
            .map(|(i, pin)| {
                self.checked(&Receipt {
                    sequence: i as u64 + 1,
                    sha256: pin.as_str().ok_or(Error::Corrupt)?.into(),
                })
            })
            .collect()
    }
}
impl SourceRecorder for HistoryRecorder {
    fn capture_id(&self) -> &str {
        &self.capture
    }
    fn append(&mut self, row: &SourceObservation) -> onlyalpha_wasm_host::Result<Receipt> {
        if self.receipts.len() >= self.pages.len() {
            return Err(evidence());
        }
        let bytes = row.encode(MAX_RECORD)?;
        let receipt = Receipt {
            sequence: self.receipts.len() as u64 + 1,
            sha256: sha256_hex(&bytes),
        };
        retain(
            &self.directory,
            &format!("page-{}", receipt.sequence),
            &bytes,
        )
        .map_err(|_| evidence())?;
        self.checked(&receipt).map_err(|_| evidence())?;
        self.receipts.push(receipt.clone());
        Ok(receipt)
    }
    fn read_confirmed(
        &mut self,
        receipt: &Receipt,
    ) -> onlyalpha_wasm_host::Result<SourceObservation> {
        self.checked(receipt).map_err(|_| evidence())
    }
    fn finish(
        &mut self,
        operation: &OperationRequest,
        receipts: &[Receipt],
    ) -> onlyalpha_wasm_host::Result<()> {
        if receipts != self.receipts || receipts.len() != self.pages.len() {
            return Err(evidence());
        }
        for receipt in receipts {
            if self.read_confirmed(receipt)?.operation != *operation {
                return Err(evidence());
            }
        }
        let doc = json!({"capture":self.capture,"pages":receipts.iter().map(|r|&r.sha256).collect::<Vec<_>>()});
        let (text, _) = canonical(&doc).map_err(|_| evidence())?;
        retain(&self.directory, "complete.json", text.as_bytes()).map_err(|_| evidence())
    }
    fn confirm_stream_ready(
        &mut self,
        _: &OperationRequest,
        _: &[Receipt],
        _: Option<i64>,
    ) -> onlyalpha_wasm_host::Result<()> {
        Err(evidence())
    }
}
