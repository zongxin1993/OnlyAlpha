//! Backend Novelty authority for the finite Research admission contract.

mod files;
mod identity;
mod postgres;
mod profile;

use std::{collections::BTreeMap, fmt, path::Path};

use onlyalpha_json::{Value, encode_record, json, parse_record};
use tokio_postgres::Transaction;

use crate::{
    admission::CommandId,
    storage::{AuthoritySession, AuthorityTransaction, StorageError, sha256_hex},
};
use files::{Barrier, Directory};
pub(crate) use identity::NoveltySubject;
use profile::{ALL_FAMILIES, MANUAL_FAMILY, PG_FAMILIES, SOURCE_LOCK};

const MAX_ENTRIES: usize = 32768;
const LIMIT: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Missing,
    MissingExtension,
    Invalid,
    Unavailable,
    Conflict,
    Stale,
    OutcomeUnknown,
}

impl fmt::Display for Error {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::Missing => "缺少原 Novelty 或来源证据",
            Self::MissingExtension => "缺少当前 Qualification 来源扩展",
            Self::Invalid => "Novelty 来源、原决定或受理证据不匹配",
            Self::Unavailable => "Novelty 权威或完整来源暂不可用",
            Self::Conflict => "原 Novelty 命令或来源存在冲突",
            Self::Stale => "相同评估主题已有受理，须观察原命令",
            Self::OutcomeUnknown => "Novelty 发布结果未知，须查回原命令",
        })
    }
}

impl std::error::Error for Error {}

impl From<StorageError> for Error {
    fn from(error: StorageError) -> Self {
        if error == StorageError::OutcomeUnknown {
            Self::OutcomeUnknown
        } else {
            Self::Unavailable
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

pub(crate) struct OriginalAdmission<'a> {
    pub(crate) command_id: &'a str,
    pub(crate) run_id: &'a str,
    pub(crate) command_fingerprint: &'a str,
    pub(crate) admission_fingerprint: &'a str,
    pub(crate) specification: &'a Value,
    pub(crate) namespace: &'a str,
}

/// Verify the immutable operational relation through the original PostgreSQL
/// facts. Current Novelty source projections are used only for new admission.
pub(crate) async fn verify_original_admission(
    tx: &Transaction<'_>,
    original: OriginalAdmission<'_>,
) -> Result<()> {
    postgres::exact_admission(tx, original).await.map(|_| ())
}

pub(crate) struct NoveltyAuthority {
    research: Directory,
    namespace: String,
}

/// Keep both historical source locks until the original writer finishes COMMIT.
pub(crate) struct ExtensionHold {
    _barriers: BTreeMap<String, Barrier>,
}

impl NoveltyAuthority {
    /// The deployment operation requires the original singleton writer and a
    /// separately provisioned, pristine PostgreSQL semantic namespace.
    pub(crate) async fn initialize_fresh(
        authority: &AuthorityTransaction<'_, '_>,
        root: &Path,
        namespace: &str,
    ) -> Result<()> {
        let tx = authority.sql();
        postgres::verify_namespace(tx, namespace).await?;
        match Directory::open(root)?.child("research") {
            Ok(research) => profile::verify_base(&research, namespace)?,
            Err(Error::Missing) => {
                postgres::verify_pristine(tx).await?;
                profile::initialize(root, namespace)?;
            }
            Err(error) => return Err(error),
        }
        postgres::verify_namespace(tx, namespace).await
    }

    pub(crate) async fn extend_strategy(
        authority: &AuthorityTransaction<'_, '_>,
        root: &Path,
        namespace: &str,
    ) -> Result<()> {
        let tx = authority.sql();
        postgres::verify_namespace(tx, namespace).await?;
        profile::extend(root, namespace)?;
        postgres::verify_namespace(tx, namespace).await
    }

    pub(crate) fn open(root: &Path, namespace: &str) -> Result<Self> {
        let owner = Self::open_history(root, namespace)?;
        profile::verify_manual(&owner.research, namespace)?;
        Ok(owner)
    }

    pub(crate) fn manual_policy(root: &Path, namespace: &str) -> Result<Value> {
        let owner = Self::open_history(root, namespace)?;
        profile::verify_manual(&owner.research, namespace)
    }

    pub(crate) fn verify_manual_policy_record(policy: &Value) -> Result<()> {
        profile::verify_manual_policy_record(policy)
    }

    pub(crate) async fn extend_manual(
        authority: &AuthorityTransaction<'_, '_>,
        root: &Path,
        namespace: &str,
    ) -> Result<ExtensionHold> {
        let tx = authority.sql();
        postgres::verify_namespace(tx, namespace).await?;
        let owner = Self::open_history(root, namespace)?;
        profile::verify_extension(&owner.research, namespace)?;
        let barriers = owner.lock_source_paths()?;
        let frontier = postgres::frontier(tx, true).await?;
        let history = postgres::history(tx, frontier, true).await?;
        check_qualification_directories(&barriers)?;
        match owner.research.read(profile::MANUAL_EXTENSION) {
            Ok(_) => owner.recheck_manual(tx, &history, None).await?,
            Err(Error::Missing) => {
                // A database cut (even an empty one) proves that enum3 was
                // already enabled. Losing the marker cannot reset this owner.
                let prior: bool = tx.query_one(
                    "SELECT EXISTS (SELECT FROM public.research_source_closed_cut WHERE source_family=$1)",
                    &[&MANUAL_FAMILY],
                ).await.map_err(postgres::db)?.try_get(0).map_err(|_|Error::Invalid)?;
                if prior || history.has_qualifications() {
                    return Err(Error::MissingExtension);
                }
                owner.require_unpublished_decisions()?;
                profile::stage_manual(&owner.research, namespace)?;
                authority.verify().await?;
                if postgres::frontier(tx, false).await? != frontier {
                    return Err(Error::Conflict);
                }
                check_qualification_directories(&barriers)?;
                verify_barriers(&barriers)?;
                owner.require_unpublished_decisions()?;
                profile::publish_manual(&owner.research, namespace)?;
            }
            Err(error) => return Err(error),
        }
        Ok(ExtensionHold {
            _barriers: barriers,
        })
    }

    fn require_unpublished_decisions(&self) -> Result<()> {
        for name in ["novelty-decision-groups", "novelty-decisions"] {
            if !self.research.child(name)?.names()?.is_empty() {
                return Err(Error::Invalid);
            }
        }
        Ok(())
    }

    async fn recheck_manual(
        &self,
        tx: &Transaction<'_>,
        history: &postgres::History,
        verified: Option<&postgres::History>,
    ) -> Result<()> {
        use crate::admission::AdmissionError;
        let policy = profile::verify_manual(&self.research, &self.namespace)?;
        for (locator, source) in history.new_qualifications(verified)? {
            if source["command_id"] != locator
                || source["policy_fingerprint"] != policy["policy_fingerprint"]
            {
                return Err(Error::Invalid);
            }
            crate::admission::verify_manual_decision(tx, &self.namespace, source, &policy)
                .await
                .map_err(|error| match error {
                    AdmissionError::MissingEvidence => Error::Missing,
                    AdmissionError::NoveltyExtensionMissing => Error::MissingExtension,
                    AdmissionError::Unavailable
                    | AdmissionError::InputBudgetExceeded
                    | AdmissionError::Configuration(_)
                    | AdmissionError::Denied => Error::Unavailable,
                    AdmissionError::OutcomeUnknown => Error::OutcomeUnknown,
                    AdmissionError::Conflict
                    | AdmissionError::Corrupt
                    | AdmissionError::Invalid => Error::Invalid,
                })?;
        }
        Ok(())
    }

    pub(crate) fn open_history(root: &Path, namespace: &str) -> Result<Self> {
        let research = Directory::open(root)?.child("research")?;
        profile::verify_base(&research, namespace)?;
        Ok(Self {
            research,
            namespace: namespace.to_owned(),
        })
    }

    /// Seal a decision only after the exact cut's PostgreSQL commit is known.
    /// The original command lock also protects the separate immutable publication.
    pub(crate) async fn issue(
        &self,
        session: &mut AuthoritySession,
        command: &CommandId,
        subject: &NoveltySubject,
    ) -> Result<Decision> {
        let lock = self
            .research
            .child("novelty-decision-authority-locks")?
            .lock(&format!("{}.lock", command.as_str()), true)?;
        let (group, cuts) = session
            .durable(async |authority| {
                authority.lock_command(command).await?;
                let tx = authority.sql();
                postgres::verify_namespace(tx, &self.namespace).await?;
                lock_subject(tx, &subject.guard_key()?).await?;
                self.ensure_no_single_decision(command)?;
                if let Some(existing) = self.load_group(command)? {
                    let cuts = self.source_barriers()?;
                    self.verify_original(authority, command, subject, &existing, &cuts)
                        .await?;
                    return Ok::<_, Error>((existing, cuts));
                }
                let cuts = self.source_barriers()?;
                let projection = self.capture(authority, &cuts, subject, None).await?;
                self.write_projection(&projection)?;
                verify_barriers(&cuts)?;
                let group =
                    identity::decision_group(command, subject, &projection, &profile::policy()?)?;
                Ok((group, cuts))
            })
            .await?;
        lock.verify()?;
        verify_barriers(&cuts)?;
        self.research.child("novelty-decision-groups")?.put(
            command.as_str(),
            "group.json",
            &group,
        )?;
        self.research.verify().map_err(|_| Error::OutcomeUnknown)?;
        Decision::from_group(group)
    }

    /// Reconstruct the exact originally signed decision from retained source
    /// cuts. The application must first verify observation authorization.
    pub(crate) async fn observe(
        &self,
        session: &mut AuthoritySession,
        command: &CommandId,
        subject: &NoveltySubject,
    ) -> Result<Decision> {
        let group = self.load_group(command)?.ok_or(Error::Missing)?;
        let cuts = self.source_barriers()?;
        session
            .control_snapshot(async |authority| {
                postgres::verify_namespace(authority.sql(), &self.namespace).await?;
                self.verify_original(authority, command, subject, &group, &cuts)
                    .await
                    .map(|_| ())
            })
            .await?;
        Decision::from_group(group)
    }

    /// The surrounding admission has already taken the original command lock.
    /// The returned proof must outlive the application transaction's COMMIT.
    pub(crate) async fn authorize_action(
        &self,
        authority: &AuthorityTransaction<'_, '_>,
        command: &CommandId,
        subject: &NoveltySubject,
    ) -> Result<ActionProof> {
        let tx = authority.sql();
        postgres::verify_namespace(tx, &self.namespace).await?;
        let guard = subject.guard_key()?;
        lock_subject(tx, &guard).await?;
        let cuts = self.source_barriers()?;
        let group = self.load_group(command)?.ok_or(Error::Missing)?;
        let projection = self
            .capture(authority, &cuts, subject, Some((command, &group)))
            .await?;
        self.write_projection(&projection)?;
        let (_, fresh) = identity::absence_queries(subject, &projection)?;
        let original = &group["members"][0]["witness"]["proofs"][0]["proof"];
        if original["proof_status"] != fresh["proof_status"]
            || original["ordered_matches"] != fresh["ordered_matches"]
        {
            return Err(Error::Stale);
        }
        let member = json!({
            "schema_version":1, "ordinal":0, "evaluation_subject_fingerprint":subject.fingerprint()?,
            "novelty_decision_fingerprint":group["members"][0]["decision"]["decision_fingerprint"],
            "canonical_intent_fingerprint":group["members"][0]["decision"]["canonical_intent_fingerprint"],
            "decision_time_proof_fingerprint":original["result_fingerprint"],
            "action_time_proof_fingerprint":fresh["result_fingerprint"], "same_subject_guard_key":guard,
        });
        Ok(ActionProof {
            namespace: self.namespace.clone(),
            command: command.clone(),
            xid: postgres::xid(tx).await?,
            group: pin(&group["group_fingerprint"])?.to_owned(),
            subject_set: subject.set_fingerprint()?,
            manifest: pin(&projection["source_manifest"]["manifest_fingerprint"])?.to_owned(),
            member,
            cuts,
        })
    }

    fn source_barriers(&self) -> Result<BTreeMap<String, Barrier>> {
        profile::verify_base(&self.research, &self.namespace)?;
        profile::verify_manual(&self.research, &self.namespace)?;
        self.lock_source_paths()
    }

    fn lock_source_paths(&self) -> Result<BTreeMap<String, Barrier>> {
        let mut barriers = BTreeMap::new();
        for parts in profile::source_paths() {
            let directory = self.research.nested(parts)?;
            let barrier = directory.lock(SOURCE_LOCK, false)?;
            barriers.insert(parts.join("/"), barrier);
        }
        verify_barriers(&barriers)?;
        check_qualification_directories(&barriers)?;
        Ok(barriers)
    }

    async fn capture(
        &self,
        authority: &AuthorityTransaction<'_, '_>,
        barriers: &BTreeMap<String, Barrier>,
        subject: &NoveltySubject,
        original: Option<(&CommandId, &Value)>,
    ) -> Result<Value> {
        let tx = authority.sql();
        let frontier = postgres::frontier(tx, true).await?;
        // Both cuts are now protected by the same source barriers and frontier
        // lock. Reopen the original first, including its own lifecycle and cuts.
        let verified = match original {
            Some((command, group)) => Some(
                self.verify_original(authority, command, subject, group, barriers)
                    .await?,
            ),
            None => None,
        };
        let history = postgres::history(tx, frontier, true).await?;
        self.recheck_manual(tx, &history, verified.as_ref()).await?;
        let records = history
            .verify_admissions(authority, &subject.fingerprint()?, &self.namespace)
            .await?;
        let mut refs = Vec::new();
        for family in ALL_FAMILIES {
            let cut = if PG_FAMILIES.contains(&family) || family == MANUAL_FAMILY {
                let cut = history.cut(family, frontier)?;
                postgres::write_cut(tx, &cut, frontier).await?;
                cut
            } else {
                let (name, version) = profile::source_for(family, 1)?;
                let barrier = barriers.get(name).ok_or(Error::Missing)?;
                profile::require_empty_source(barrier)?;
                let cut = file_cut(family, version, 1)?;
                write_file_cut(&barrier.directory, &cut)?;
                cut
            };
            refs.push(cut_reference(&cut));
        }
        let manifest = signed(
            json!({"schema_version":1, "mandatory_family_set_version":1, "cuts":refs}),
            "manifest_fingerprint",
            None,
        )?;
        identity::project(manifest, records)
    }

    async fn verify_original(
        &self,
        authority: &AuthorityTransaction<'_, '_>,
        command: &CommandId,
        subject: &NoveltySubject,
        group: &Value,
        barriers: &BTreeMap<String, Barrier>,
    ) -> Result<postgres::History> {
        let tx = authority.sql();
        let witness = &group["members"][0]["witness"];
        let manifest = &witness["source_manifest"];
        verify_signed(manifest, "manifest_fingerprint", None)?;
        let refs = manifest["cuts"].as_array().ok_or(Error::Invalid)?;
        if refs.len() != ALL_FAMILIES.len() {
            return Err(Error::Invalid);
        }
        let frontier = cut_frontier(refs)?;
        if frontier > postgres::frontier(tx, false).await? {
            return Err(Error::Invalid);
        }
        let history = postgres::history(tx, frontier, false).await?;
        self.recheck_manual(tx, &history, None).await?;
        let records = history
            .verify_admissions(authority, &subject.fingerprint()?, &self.namespace)
            .await?;
        verify_retained_cuts(tx, &history, frontier, refs, barriers).await?;
        let projection = identity::project(manifest.clone(), records)?;
        if projection["revision_fingerprint"] != witness["projection_revision_fingerprint"] {
            return Err(Error::Invalid);
        }
        let revision = pin(&projection["revision_fingerprint"])?;
        let retained = self
            .research
            .nested(&[
                "experiment-memory",
                "revisions",
                "sha256",
                &revision[..2],
                revision,
            ])?
            .read("projection.json")?;
        if projection != retained {
            return Err(Error::Invalid);
        }
        let computed =
            identity::decision_group(command, subject, &projection, &profile::policy()?)?;
        if *group != computed {
            return Err(Error::Conflict);
        }
        verify_barriers(barriers)?;
        Ok(history)
    }

    fn ensure_no_single_decision(&self, command: &CommandId) -> Result<()> {
        match self
            .research
            .child("novelty-decisions")?
            .child(command.as_str())
        {
            Err(Error::Missing) => Ok(()),
            Ok(_) => Err(Error::Conflict),
            Err(error) => Err(error),
        }
    }

    fn write_projection(&self, projection: &Value) -> Result<()> {
        let revision = pin(&projection["revision_fingerprint"])?;
        self.research
            .create_nested(&["experiment-memory", "revisions", "sha256", &revision[..2]])?
            .put(revision, "projection.json", projection)
    }

    fn load_group(&self, command: &CommandId) -> Result<Option<Value>> {
        let parent = self.research.child("novelty-decision-groups")?;
        let selected = match parent.child(command.as_str()) {
            Ok(selected) => selected,
            Err(Error::Missing) => return Ok(None),
            Err(error) => return Err(error),
        };
        let group = selected.read("group.json")?;
        if selected.names()? != ["group.json"]
            || group["product_command_id"] != command.as_str()
            || group["members"].as_array().map(Vec::len) != Some(1)
        {
            return Err(Error::Invalid);
        }
        verify_signed(
            &group,
            "group_fingerprint",
            Some("onlyalpha.research.novelty-decision-group-v1"),
        )?;
        Ok(Some(group))
    }
}

pub(crate) struct Decision {
    group: String,
    decision: String,
    outcome: &'static str,
}

impl Decision {
    fn from_group(group: Value) -> Result<Self> {
        let decision = &group["members"][0]["decision"];
        let outcome = match decision["outcome"].as_str() {
            Some("ADMIT") => "ADMIT",
            _ => return Err(Error::Invalid),
        };
        Ok(Self {
            group: pin(&group["group_fingerprint"])?.to_owned(),
            decision: pin(&decision["decision_fingerprint"])?.to_owned(),
            outcome,
        })
    }

    pub(crate) fn group_fingerprint(&self) -> &str {
        &self.group
    }
    pub(crate) fn decision_fingerprint(&self) -> &str {
        &self.decision
    }
    pub(crate) fn outcome(&self) -> &str {
        self.outcome
    }
}

pub(crate) struct ActionProof {
    namespace: String,
    command: CommandId,
    xid: String,
    group: String,
    subject_set: String,
    manifest: String,
    member: Value,
    cuts: BTreeMap<String, Barrier>,
}

impl ActionProof {
    pub(crate) fn parent_record(&self, command_fingerprint: &str, run_id: &str) -> Result<Value> {
        if !crate::storage::uuid4(run_id) || !is_pin(command_fingerprint) {
            return Err(Error::Invalid);
        }
        postgres::parent_record(
            self.command.as_str(),
            &json!({
                "command_fingerprint":command_fingerprint, "run_id":run_id,
                "decision_group_fingerprint":self.group, "subject_set_fingerprint":self.subject_set,
                "action_source_manifest_fingerprint":self.manifest,
            }),
            std::slice::from_ref(&self.member),
        )
    }

    pub(crate) async fn persist(
        &self,
        authority: &AuthorityTransaction<'_, '_>,
        command_fingerprint: &str,
        run_id: &str,
    ) -> Result<()> {
        let tx = authority.sql();
        postgres::verify_namespace(tx, &self.namespace).await?;
        if postgres::xid(tx).await? != self.xid {
            return Err(Error::Invalid);
        }
        verify_barriers(&self.cuts)?;
        let record = self.parent_record(command_fingerprint, run_id)?;
        let admission = pin(&record["admission_fingerprint"])?;
        tx.execute(
            "INSERT INTO public.research_novelty_admission (
                command_id,command_fingerprint,decision_group_fingerprint,subject_set_fingerprint,
                action_source_manifest_fingerprint,runtime_work_id,run_id,admission_fingerprint,schema_version
             ) VALUES ($1::text::uuid,$2,$3,$4,$5,$6,$6::text::uuid,$7,2)",
            &[&self.command.as_str(), &command_fingerprint, &self.group, &self.subject_set, &self.manifest, &run_id, &admission],
        ).await.map_err(postgres::db)?;
        tx.execute(
            "INSERT INTO public.research_novelty_admission_subject (
                command_id,admission_fingerprint,ordinal,evaluation_subject_fingerprint,
                novelty_decision_fingerprint,canonical_intent_fingerprint,decision_time_proof_fingerprint,
                action_time_proof_fingerprint,same_subject_guard_key,schema_version
             ) VALUES ($1::text::uuid,$2,0,$3,$4,$5,$6,$7,$8,1)",
            &[&self.command.as_str(), &admission, &pin(&self.member["evaluation_subject_fingerprint"])?,
              &pin(&self.member["novelty_decision_fingerprint"])?, &pin(&self.member["canonical_intent_fingerprint"])?,
              &pin(&self.member["decision_time_proof_fingerprint"])?, &pin(&self.member["action_time_proof_fingerprint"])?,
              &pin(&self.member["same_subject_guard_key"])?],
        ).await.map_err(postgres::db)?;
        verify_barriers(&self.cuts)
    }
}

fn check_qualification_directories(barriers: &BTreeMap<String, Barrier>) -> Result<()> {
    for path in profile::QUALIFICATION_PATHS {
        let lock = barriers.get(&path.join("/")).ok_or(Error::Missing)?;
        profile::require_empty_source(lock)?;
    }
    Ok(())
}

async fn verify_retained_cuts(
    tx: &Transaction<'_>,
    history: &postgres::History,
    frontier: i64,
    refs: &[Value],
    barriers: &BTreeMap<String, Barrier>,
) -> Result<()> {
    for (family, reference) in ALL_FAMILIES.into_iter().zip(refs) {
        let version = reference["enumeration_contract_version"]
            .as_u64()
            .ok_or(Error::Invalid)?;
        let expected = if PG_FAMILIES.contains(&family) || family == MANUAL_FAMILY {
            let cut = history.cut(family, frontier)?;
            postgres::verify_cut(tx, &cut, frontier).await?;
            cut
        } else {
            let (name, schema) = profile::source_for(family, version)?;
            let barrier = barriers.get(name).ok_or(Error::Missing)?;
            let expected = file_cut(family, schema, version)?;
            let fp = pin(&expected["cut_fingerprint"])?;
            let actual = barrier
                .directory
                .nested(&["closed-cuts", "sha256", &fp[..2], fp])?
                .read("manifest.json")?;
            if actual != expected {
                return Err(Error::Invalid);
            }
            expected
        };
        if *reference != cut_reference(&expected) {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

fn verify_barriers(barriers: &BTreeMap<String, Barrier>) -> Result<()> {
    for barrier in barriers.values() {
        barrier.verify()?;
    }
    Ok(())
}

async fn lock_subject(tx: &Transaction<'_>, guard: &str) -> Result<()> {
    tx.query_one(
        "SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1,0))",
        &[&guard],
    )
    .await
    .map_err(postgres::db)?;
    Ok(())
}

fn cut_frontier(refs: &[Value]) -> Result<i64> {
    let mut selected = None;
    for (family, reference) in ALL_FAMILIES.into_iter().zip(refs) {
        if reference["source_family"] != family
            || (family == MANUAL_FAMILY && reference["enumeration_contract_version"] != 3)
        {
            return Err(Error::Invalid);
        }
        if !PG_FAMILIES.contains(&family) && family != MANUAL_FAMILY {
            continue;
        }
        let frontier = reference["cut_boundary"]
            .as_str()
            .and_then(|value| value.strip_prefix("JOURNAL_INDEX:"))
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|frontier| (0..=MAX_ENTRIES as i64).contains(frontier))
            .ok_or(Error::Invalid)?;
        if let Some(prior) = selected
            && prior != frontier
        {
            return Err(Error::Invalid);
        }
        selected = Some(frontier);
    }
    selected.ok_or(Error::Invalid)
}

fn file_cut(family: &str, schema: u64, enumeration: u64) -> Result<Value> {
    signed(
        json!({
            "schema_version":1, "source_family":family, "source_schema_version":schema,
            "enumeration_contract_version":enumeration, "cut_boundary":"FILE_PUBLICATION_BARRIER_V1",
            "completeness_proof":"SOURCE_OWNED_EXCLUSIVE_INVENTORY_V1", "entries":[],
        }),
        "cut_fingerprint",
        None,
    )
}

fn write_file_cut(owner: &Directory, cut: &Value) -> Result<()> {
    let fingerprint = pin(&cut["cut_fingerprint"])?;
    owner
        .create_nested(&["closed-cuts", "sha256", &fingerprint[..2]])?
        .put(fingerprint, "manifest.json", cut)
}

fn cut_reference(cut: &Value) -> Value {
    json!({
        "source_family":cut["source_family"], "source_schema_version":cut["source_schema_version"],
        "enumeration_contract_version":cut["enumeration_contract_version"],
        "cut_fingerprint":cut["cut_fingerprint"], "cut_boundary":cut["cut_boundary"],
        "completeness_proof":cut["completeness_proof"],
    })
}

fn canonical(value: &Value) -> Result<String> {
    let bytes = encode_record(value, LIMIT).map_err(|_| Error::Invalid)?;
    String::from_utf8(bytes).map_err(|_| Error::Invalid)
}

fn parse(raw: &[u8]) -> Result<Value> {
    parse_record(raw, LIMIT).map_err(|_| Error::Invalid)
}

fn digest(value: &Value) -> Result<String> {
    Ok(sha256_hex(canonical(value)?.as_bytes()))
}

fn signed(mut value: Value, key: &str, domain: Option<&str>) -> Result<Value> {
    let mut identity = value.clone();
    if let Some(domain) = domain {
        identity["domain"] = json!(domain);
    }
    let digest = digest(&identity)?;
    value
        .as_object_mut()
        .ok_or(Error::Invalid)?
        .insert(key.to_owned(), Value::from(digest));
    Ok(value)
}

fn verify_signed(value: &Value, key: &str, domain: Option<&str>) -> Result<()> {
    let expected = pin(&value[key])?;
    let mut identity = value.clone();
    identity.as_object_mut().ok_or(Error::Invalid)?.remove(key);
    if signed(identity, key, domain)?[key] == expected {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

fn pin(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|text| is_pin(text))
        .ok_or(Error::Invalid)
}

fn is_pin(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(is_lower_hex)
}

fn is_lower_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}
