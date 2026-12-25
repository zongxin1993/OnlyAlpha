//! RuntimeGeneration1 validation and deterministic replay of the original journal.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::File,
    path::{Path, PathBuf},
};

use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::{Value, json};

use crate::admission::{AuthenticatedSubject, CommandId, RunCommandKind};

use super::{
    Error, LEDGER, LIFECYCLE_LOCK, LIMIT, NAMESPACE_RECORD, Result, canonical_line, checked_digest,
    digest, exact_fields, is_digest, parse_line, signed,
    storage::{Access, Directory},
    text,
};

pub(super) struct Journal {
    semantic_root: PathBuf,
    namespace_record: Value,
    directory: Directory,
    lock: File,
    exclusive: bool,
    bytes: Vec<u8>,
    history: History,
}

impl Journal {
    pub(super) fn open(
        semantic_root: &Path,
        namespace_record: Value,
        exclusive: bool,
    ) -> Result<Self> {
        let root = Directory::open(semantic_root)?;
        root.require_private()?;
        let directory = root.child(OsStr::new("runtime"))?;
        directory.require_private()?;
        let lock = directory.lock(exclusive)?;
        let bytes = directory.read(LEDGER, Access::Ledger, LIMIT)?;
        let history = History::replay(&directory, &bytes)?;
        let journal = Self {
            semantic_root: semantic_root.into(),
            namespace_record,
            directory,
            lock,
            exclusive,
            bytes,
            history,
        };
        journal.verify()?;
        Ok(journal)
    }

    pub(super) fn directory(&self) -> &Directory {
        &self.directory
    }

    pub(super) fn history(&self) -> &History {
        &self.history
    }

    pub(super) fn verify(&self) -> Result<()> {
        let parent = Directory::open(&self.semantic_root)?;
        parent.require_private()?;
        let visible = parent.child(OsStr::new("runtime"))?;
        visible.require_private()?;
        self.directory.require_same(&visible)?;
        visible.verify_file(LIFECYCLE_LOCK, Access::Ledger, &self.lock)?;
        let namespace = visible.read(NAMESPACE_RECORD, Access::Record, LIMIT)?;
        if parse_line(&namespace)? != self.namespace_record
            || visible.read(LEDGER, Access::Ledger, LIMIT)? != self.bytes
        {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    pub(super) fn append(
        &mut self,
        actor: &AuthenticatedSubject,
        at: OnlyUtcDateTime,
        event: Event<'_>,
    ) -> Result<Value> {
        if !self.exclusive {
            return Err(Error::Invalid);
        }
        self.verify()?;
        let stamped = signed(
            json!({
                "schema_version": 1,
                "sequence": self.history.events.len() + 1,
                "kind": event.kind.wire(),
                "occurred_at": utc(at),
                "actor": actor.id(),
                "generation_fingerprint": event.generation,
                "previous_event_fingerprint": self.history.events.last().map(|event| &event["event_fingerprint"]),
                "expected_current": event.expected_current,
                "work_id": event.work,
                "reason": event.reason,
                "validation_evidence_fingerprint": event.validation
            }),
            "event_fingerprint",
        )?;
        let mut next = self.bytes.clone();
        next.extend(canonical_line(&stamped)?);
        if next.len() > LIMIT {
            return Err(Error::Limit);
        }
        let history = History::replay(&self.directory, &next)?;
        self.verify()?;
        let watches = if matches!(event.kind, EventKind::Bound | EventKind::Released) {
            super::work::LedgerWatch::unaffected(&self.directory, text(&stamped, "work_id")?)?
        } else {
            Vec::new()
        };
        self.directory.replace_ledger(&next)?;
        self.bytes = next;
        self.history = history;
        // 先钉住新文件，随后复核原目录、完整字节及锁，失败不允许旧作业续用。
        let pin = std::sync::Arc::new(
            self.directory
                .pin(LEDGER, Access::Ledger)
                .map_err(|_| Error::OutcomeUnknown)?,
        );
        self.verify().map_err(|_| Error::OutcomeUnknown)?;
        pin.verify().map_err(|_| Error::OutcomeUnknown)?;
        for watch in watches {
            watch.advance(&pin).map_err(|_| Error::OutcomeUnknown)?;
        }
        Ok(stamped)
    }
}

pub(super) struct Event<'a> {
    pub(super) kind: EventKind,
    pub(super) generation: &'a str,
    pub(super) expected_current: Value,
    pub(super) work: Value,
    pub(super) reason: Value,
    pub(super) validation: Value,
}

impl<'a> Event<'a> {
    pub(super) fn new(kind: EventKind, generation: &'a str) -> Self {
        Self {
            kind,
            generation,
            expected_current: Value::Null,
            work: Value::Null,
            reason: Value::Null,
            validation: Value::Null,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EventKind {
    Prepared,
    Validated,
    Rejected,
    Activated,
    Retired,
    Bound,
    ExactBound,
    Released,
    NewWorkClosed,
}

impl EventKind {
    pub(super) fn wire(self) -> &'static str {
        match self {
            Self::Prepared => "GenerationPrepared",
            Self::Validated => "GenerationValidated",
            Self::Rejected => "GenerationRejected",
            Self::Activated => "GenerationActivated",
            Self::Retired => "GenerationRetired",
            Self::Bound => "RuntimeWorkBound",
            Self::ExactBound => "RuntimeExactWorkBound",
            Self::Released => "RuntimeWorkReleased",
            Self::NewWorkClosed => "RuntimeNewWorkClosed",
        }
    }

    fn parse(raw: &str) -> Result<Self> {
        match raw {
            "GenerationPrepared" => Ok(Self::Prepared),
            "GenerationValidated" => Ok(Self::Validated),
            "GenerationRejected" => Ok(Self::Rejected),
            "GenerationActivated" => Ok(Self::Activated),
            "GenerationRetired" => Ok(Self::Retired),
            "RuntimeWorkBound" => Ok(Self::Bound),
            "RuntimeExactWorkBound" => Ok(Self::ExactBound),
            "RuntimeWorkReleased" => Ok(Self::Released),
            "RuntimeNewWorkClosed" => Ok(Self::NewWorkClosed),
            _ => Err(Error::Corrupt),
        }
    }

    fn has_work(self) -> bool {
        matches!(
            self,
            Self::Bound | Self::ExactBound | Self::Released | Self::NewWorkClosed
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Preparing,
    Ready,
    Rejected,
    Active,
    Draining,
    Retired,
}

struct Work {
    original: usize,
    release: Option<usize>,
}

#[derive(Default)]
pub(super) struct History {
    states: BTreeMap<String, State>,
    active: Option<String>,
    activations: BTreeMap<String, usize>,
    works: BTreeMap<String, Work>,
    closed: BTreeSet<String>,
    events: Vec<Value>,
}

impl History {
    pub(super) fn contains_generation(&self, generation: &str) -> bool {
        self.states.contains_key(generation)
    }

    pub(super) fn is_preparing(&self, generation: &str) -> bool {
        self.states.get(generation) == Some(&State::Preparing)
    }

    pub(super) fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub(super) fn require_activation_candidate(&self, generation: &str) -> Result<()> {
        if matches!(
            self.states.get(generation),
            Some(State::Ready | State::Draining)
        ) {
            Ok(())
        } else {
            Err(Error::NotReady)
        }
    }

    pub(super) fn require_activation_candidate_or_active(&self, generation: &str) -> Result<()> {
        if self.active() == Some(generation) {
            Ok(())
        } else {
            self.require_activation_candidate(generation)
        }
    }

    pub(super) fn activation_receipt(&self, command: &str) -> Option<&Value> {
        self.activations
            .get(command)
            .and_then(|index| self.events.get(*index))
    }

    pub(super) fn binding(&self, work: &str) -> Option<&Value> {
        self.works
            .get(work)
            .and_then(|work| self.events.get(work.original))
    }

    pub(super) fn release_receipt(
        &self,
        kind: RunCommandKind,
        work: &str,
        owner: &str,
        generation: &str,
    ) -> Result<Option<&Value>> {
        let work = self.works.get(work).ok_or(Error::Missing)?;
        let original = &self.events[work.original];
        if original["kind"] != EventKind::Bound.wire()
            || original["reason"] != super::work_reason(kind)
            || original["actor"] != owner
            || original["generation_fingerprint"] != generation
        {
            return Err(Error::WorkBindingConflict);
        }
        Ok(work.release.map(|index| &self.events[index]))
    }

    pub(super) fn verify_work_binding(
        &self,
        kind: RunCommandKind,
        work: &str,
        owner: &str,
        generation: &str,
    ) -> Result<()> {
        if self
            .release_receipt(kind, work, owner, generation)?
            .is_some()
            || self.closed.contains(work)
            || !matches!(
                self.states.get(generation),
                Some(State::Active | State::Draining)
            )
        {
            return Err(Error::WorkBindingConflict);
        }
        Ok(())
    }

    fn replay(directory: &Directory, bytes: &[u8]) -> Result<Self> {
        let mut history = Self::default();
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            if history.events.len() >= 32768 {
                return Err(Error::Limit);
            }
            let event = parse_line(line)?;
            history.verify_event(&event)?;
            history.apply(directory, &event)?;
            history.events.push(event);
        }
        Ok(history)
    }

    fn verify_event(&self, event: &Value) -> Result<()> {
        exact_fields(
            event,
            &[
                "schema_version",
                "sequence",
                "kind",
                "occurred_at",
                "actor",
                "generation_fingerprint",
                "previous_event_fingerprint",
                "expected_current",
                "work_id",
                "reason",
                "validation_evidence_fingerprint",
                "event_fingerprint",
            ],
        )?;
        let actor = text(event, "actor")?;
        if event["schema_version"] != 1
            || event["sequence"].as_u64() != Some(self.events.len() as u64 + 1)
            || event["previous_event_fingerprint"]
                != self
                    .events
                    .last()
                    .map_or(Value::Null, |prior| prior["event_fingerprint"].clone())
            || actor.len() > 512
            || actor.trim() != actor
            || actor.chars().any(char::is_control)
        {
            return Err(Error::Corrupt);
        }
        let timestamp = text(event, "occurred_at")?
            .parse()
            .map_err(|_| Error::Corrupt)?;
        let kind = EventKind::parse(text(event, "kind")?)?;
        for key in ["generation_fingerprint", "event_fingerprint"] {
            if !is_digest(text(event, key)?) {
                return Err(Error::Corrupt);
            }
        }
        if (kind != EventKind::Activated && !event["expected_current"].is_null())
            || (kind == EventKind::Activated
                && !event["expected_current"].is_null()
                && !is_digest(text(event, "expected_current")?))
            || (kind != EventKind::Validated && !event["validation_evidence_fingerprint"].is_null())
            || (kind.has_work() && text(event, "work_id")?.len() > 512)
            || (!kind.has_work() && !event["work_id"].is_null())
            || (!event["reason"].is_null() && !event["reason"].is_string())
        {
            return Err(Error::Corrupt);
        }
        let mut canonical = event.clone();
        canonical["occurred_at"] = utc(timestamp).into();
        checked_digest(&canonical, "event_fingerprint")?;
        Ok(())
    }

    fn apply(&mut self, directory: &Directory, event: &Value) -> Result<()> {
        use EventKind::*;

        let generation = text(event, "generation_fingerprint")?;
        let kind = EventKind::parse(text(event, "kind")?)?;
        let state = self.states.get(generation).copied();
        let index = self.events.len();
        match kind {
            Prepared if state.is_none() => {
                load_manifest(directory, generation)?;
                self.states.insert(generation.into(), State::Preparing);
            }
            Validated if state == Some(State::Preparing) => {
                let manifest = load_manifest(directory, generation)?;
                verify_validation(directory, &manifest, event)?;
                self.states.insert(generation.into(), State::Ready);
            }
            Rejected if state == Some(State::Preparing) => {
                self.states.insert(generation.into(), State::Rejected);
            }
            Activated
                if matches!(state, Some(State::Ready | State::Draining))
                    && self.active() != Some(generation)
                    && event["expected_current"] == json!(self.active) =>
            {
                self.apply_activation_command(event)?;
                if let Some(previous) = self.active.replace(generation.into()) {
                    self.states.insert(previous, State::Draining);
                }
                self.states.insert(generation.into(), State::Active);
            }
            Retired if state == Some(State::Draining) => {
                if self.works.values().any(|work| {
                    work.release.is_none()
                        && self.events[work.original]["generation_fingerprint"] == generation
                }) {
                    return Err(Error::Corrupt);
                }
                self.states.insert(generation.into(), State::Retired);
            }
            Bound | ExactBound
                if matches!(state, Some(State::Ready | State::Active | State::Draining)) =>
            {
                let work = text(event, "work_id")?;
                text(event, "reason")?;
                if self.works.contains_key(work)
                    || self.closed.contains(work)
                    || (kind == Bound && self.active() != Some(generation))
                {
                    return Err(Error::Corrupt);
                }
                self.works.insert(
                    work.into(),
                    Work {
                        original: index,
                        release: None,
                    },
                );
            }
            Released => {
                let work = text(event, "work_id")?;
                let prior = self.works.get_mut(work).ok_or(Error::Corrupt)?;
                let original = &self.events[prior.original];
                if prior.release.is_some()
                    || original["generation_fingerprint"] != generation
                    || original["reason"] != event["reason"]
                    || (original["kind"] == Bound.wire()
                        && matches!(original["reason"].as_str(), Some("research" | "backtest"))
                        && original["actor"] != event["actor"])
                {
                    return Err(Error::Corrupt);
                }
                prior.release = Some(index);
            }
            NewWorkClosed
                if matches!(
                    state,
                    Some(State::Ready | State::Active | State::Draining | State::Retired)
                ) =>
            {
                let work = text(event, "work_id")?;
                let reason = parse_canonical_body(text(event, "reason")?)?;
                exact_fields(&reason, &["owner", "closure_reason"])?;
                text(&reason, "owner")?;
                text(&reason, "closure_reason")?;
                if let Some(binding) = self.works.get(work) {
                    let original = &self.events[binding.original];
                    if binding.release.is_none()
                        || original["kind"] != Bound.wire()
                        || original["reason"] != reason["owner"]
                        || original["generation_fingerprint"] != generation
                    {
                        return Err(Error::Corrupt);
                    }
                }
                if !self.closed.insert(work.into()) {
                    return Err(Error::Corrupt);
                }
            }
            _ => return Err(Error::Corrupt),
        }
        Ok(())
    }

    fn apply_activation_command(&mut self, event: &Value) -> Result<()> {
        let Some(raw) = event["reason"]
            .as_str()
            .filter(|value| value.starts_with('{'))
        else {
            return Ok(());
        };
        let reason = parse_canonical_body(raw)?;
        exact_fields(&reason, &["contract", "command_id", "request_fingerprint"])?;
        let command = text(&reason, "command_id")?;
        if reason["contract"] != "ONLYALPHA_GENERATION_COMMAND_V1"
            || CommandId::parse(command).is_err()
            || reason["request_fingerprint"]
                != digest(&json!({
                    "operation": "ACTIVATE", "target": event["generation_fingerprint"],
                    "expected_current": event["expected_current"], "actor": event["actor"]
                }))?
            || self
                .activations
                .insert(command.into(), self.events.len())
                .is_some()
        {
            return Err(Error::Corrupt);
        }
        Ok(())
    }
}

fn parse_canonical_body(raw: &str) -> Result<Value> {
    let mut bytes = raw.as_bytes().to_vec();
    bytes.push(b'\n');
    parse_line(&bytes)
}

pub(super) fn load_manifest(root: &Directory, generation: &str) -> Result<Value> {
    let directory = root.open_path(&["runtime-generations"], false)?;
    let manifest =
        parse_line(&directory.read(&format!("{generation}.json"), Access::Record, LIMIT)?)?;
    exact_fields(
        &manifest,
        &[
            "schema_version",
            "core_execution",
            "artifact_manifest_fingerprints",
            "artifact_sha256s",
            "providers",
            "catalog_generation_fingerprint",
            "implementations",
            "private_factor_bindings",
            "runtime_generation_fingerprint",
        ],
    )?;
    let core = &manifest["core_execution"];
    exact_fields(
        core,
        &[
            "schema_version",
            "distribution_name",
            "distribution_version",
            "artifact_sha256",
        ],
    )?;
    let artifacts = sorted_digests(&manifest["artifact_sha256s"])?;
    if checked_digest(&manifest, "runtime_generation_fingerprint")? != generation
        || manifest["schema_version"] != 1
        || core["schema_version"] != 1
        || !super::identity(text(core, "distribution_name")?)
        || !super::identity(text(core, "distribution_version")?)
        || !artifacts.contains(&text(core, "artifact_sha256")?)
        || artifacts.len() != sorted_digests(&manifest["artifact_manifest_fingerprints"])?.len()
        || !is_digest(text(&manifest, "catalog_generation_fingerprint")?)
        || manifest["providers"].as_array().is_none_or(Vec::is_empty)
        || !manifest["implementations"].is_array()
        || !manifest["private_factor_bindings"].is_array()
    {
        return Err(Error::Corrupt);
    }
    for provider in manifest["providers"].as_array().ok_or(Error::Corrupt)? {
        exact_fields(
            provider,
            &[
                "provider_id",
                "provider_version",
                "provider_content_fingerprint",
                "artifact_sha256",
            ],
        )?;
        if !super::identity(text(provider, "provider_id")?)
            || !super::identity(text(provider, "provider_version")?)
            || !is_digest(text(provider, "provider_content_fingerprint")?)
            || !artifacts.contains(&text(provider, "artifact_sha256")?)
        {
            return Err(Error::Corrupt);
        }
    }
    Ok(manifest)
}

fn sorted_digests(list: &Value) -> Result<Vec<&str>> {
    let items = list.as_array().ok_or(Error::Corrupt)?;
    let mut values = Vec::with_capacity(items.len());
    for item in items {
        let item = item
            .as_str()
            .filter(|value| is_digest(value))
            .ok_or(Error::Corrupt)?;
        if values.last().is_some_and(|previous| *previous >= item) {
            return Err(Error::Corrupt);
        }
        values.push(item);
    }
    if values.is_empty() {
        return Err(Error::Corrupt);
    }
    Ok(values)
}

fn verify_validation(root: &Directory, manifest: &Value, event: &Value) -> Result<()> {
    let generation = text(event, "generation_fingerprint")?;
    let directory = root.open_path(&["runtime-generation-validation"], false)?;
    let validation =
        parse_line(&directory.read(&format!("{generation}.json"), Access::Record, LIMIT)?)?;
    let shared = [
        "artifact_manifest_fingerprints",
        "artifact_sha256s",
        "providers",
        "catalog_generation_fingerprint",
        "implementations",
        "private_factor_bindings",
    ];
    let fields: Vec<_> = [
        "schema_version",
        "validation_contract_version",
        "runtime_generation_fingerprint",
        "core_execution_fingerprint",
        "validation_evidence_fingerprint",
    ]
    .into_iter()
    .chain(shared)
    .collect();
    exact_fields(&validation, &fields)?;
    if validation["schema_version"] != 1
        || validation["validation_contract_version"] != "ONLYALPHA_RUNTIME_GENERATION_VALIDATION@1"
        || validation["runtime_generation_fingerprint"] != generation
        || validation["core_execution_fingerprint"] != digest(&manifest["core_execution"])?
        || event["validation_evidence_fingerprint"]
            != checked_digest(&validation, "validation_evidence_fingerprint")?
        || shared
            .iter()
            .any(|field| validation[field] != manifest[field])
    {
        return Err(Error::Corrupt);
    }
    Ok(())
}

fn utc(at: OnlyUtcDateTime) -> String {
    format!("{}+00:00", at.to_string().trim_end_matches('Z'))
}
