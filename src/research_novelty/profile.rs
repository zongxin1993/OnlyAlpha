use std::path::Path;

use onlyalpha_json::{Value, json};

use super::files::{Barrier, Directory, random_hex};
use super::{Error, Result, signed, verify_signed};

pub(super) const PROFILE: &str = ".onlyalpha-factor-research-owner-profile.json";
pub(super) const EXTENSION: &str = ".onlyalpha-strategy-research-owner-extension-v1.json";
pub(super) const MANUAL_EXTENSION: &str = ".onlyalpha-strategy-research-owner-extension-v2.json";
pub(super) const MANUAL_FAMILY: &str = "QUALIFICATION_DECISION";
const MANUAL_STAGE: &str = ".stage-onlyalpha-strategy-research-owner-extension-v2.json";
const MANUAL_PARENT: &[&str] = &["strategy", "qualification-policies"];
const MANUAL_POLICY_STAGE: &str = ".stage-manual-backtest-1";
const STORE: &str = ".onlyalpha-semantic-store.json";
const PROFILE_DIGEST: &str = "e65c1f68866533f9779f85f6f254ce1b43115ea22b6a33bb4cd7af31ba8fc01b";
const POLICY_DIGEST: &str = "84c78af3aa013a6b8c74cb73c85b2ee94ea641305dcdda5c5a780ca88b6d1d5b";
const POLICY_ROOT: &[&str] = &["novelty-policies", "onlyalpha.factor-research", "1"];
const QUAL_POLICY_ROOT: &[&str] = &[
    "strategy",
    "qualification-policies",
    "experimental-backtest",
    "1",
];
const QUAL_SIM_ROOT: &[&str] = &[
    "strategy",
    "qualification-policies",
    "experimental-sim",
    "1",
];
const LEGACY_QUALIFICATION: &str = "qualification-decisions";
const ACTIVE_QUALIFICATION: &[&str] = &["strategy", "qualification-decisions"];
pub(super) const QUALIFICATION_PATHS: [&[&str]; 2] =
    [&[LEGACY_QUALIFICATION], ACTIVE_QUALIFICATION];
const EVIDENCE_AUXILIARY: [&str; 2] = ["calculation-results", "calculation-execution-evidence"];
const TS_ARTIFACTS: &[&str] = &["artifacts", "research-time-series-v1", "sha256"];
const STRATEGY_ARTIFACTS: &[&str] = &["artifacts", "research-strategy-v1", "runs"];
const EQUIVALENCE: &[&str] = &["evidence-v2", "sha256"];
pub(super) const PG_FAMILIES: [&str; 4] = [
    "PRODUCT_COMMAND_ADMISSION",
    "PRODUCT_COMMAND_RECEIPT",
    "RESEARCH_ATTEMPT",
    "RESEARCH_RUN",
];
const SOURCES: [(&str, &str, u64); 7] = [
    ("AGENT_PROVENANCE", "agent-provenance", 2),
    ("QUALIFICATION_DECISION", LEGACY_QUALIFICATION, 1),
    ("RESEARCH_FACTOR_PAIR_STATISTICS", "statistics-results", 1),
    ("RESEARCH_RESULT", "results", 3),
    ("RESEARCH_STATISTICS", "statistics-results", 2),
    ("RESEARCH_SUMMARY_STATISTICS", "statistics-results", 1),
    ("SEARCH_PROVENANCE", "search-provenance", 3),
];

pub(super) const ALL_FAMILIES: [&str; 11] = [
    "AGENT_PROVENANCE",
    "PRODUCT_COMMAND_ADMISSION",
    "PRODUCT_COMMAND_RECEIPT",
    "QUALIFICATION_DECISION",
    "RESEARCH_ATTEMPT",
    "RESEARCH_FACTOR_PAIR_STATISTICS",
    "RESEARCH_RESULT",
    "RESEARCH_RUN",
    "RESEARCH_STATISTICS",
    "RESEARCH_SUMMARY_STATISTICS",
    "SEARCH_PROVENANCE",
];
pub(super) const SOURCE_LOCK: &str = ".source-cut.lock";

pub(super) fn policy() -> Result<Value> {
    let rules = [
        ("CERTIFIED_NO_MATCH", "ADMIT"),
        ("EXACT_COMPLETED_EVALUATION", "REUSE"),
        ("EXACT_COMPLETED_NEGATIVE_EVIDENCE", "SUPPRESS"),
        ("OPERATIONAL_FAILURE", "REVIEW"),
        ("PROOF_INCOMPLETE", "FAIL_CLOSED"),
        ("PROOF_UNAVAILABLE", "FAIL_CLOSED"),
        ("SEARCH_OR_BUDGET_STOP", "REVIEW"),
    ];
    let policy = signed(
        json!({
            "schema_version": 1,
            "policy_id": "onlyalpha.factor-research",
            "policy_version": "1",
            "rules": rules.into_iter().map(|(condition, outcome)| json!({
                "condition": condition, "outcome": outcome,
            })).collect::<Vec<_>>(),
        }),
        "policy_fingerprint",
        Some("onlyalpha.research.novelty-policy"),
    )?;
    if policy["policy_fingerprint"] != POLICY_DIGEST {
        return Err(Error::Invalid);
    }
    Ok(policy)
}

fn profile() -> Result<Value> {
    let profile = signed(
        json!({
            "schema_version": 1,
            "contract": "ONLYALPHA_FACTOR_RESEARCH_OWNER_PROFILE_V1",
            "file_source_families": SOURCES.into_iter().map(|(family, owner, version)| json!({
                "family": family, "owner": owner, "source_schema_version": version,
                "enumeration_contract_version": 1,
            })).collect::<Vec<_>>(),
            "postgres_source_families": PG_FAMILIES,
            "policy_id": "onlyalpha.factor-research",
            "policy_version": "1",
            "policy_fingerprint": POLICY_DIGEST,
        }),
        "profile_fingerprint",
        None,
    )?;
    if profile["profile_fingerprint"] != PROFILE_DIGEST {
        return Err(Error::Invalid);
    }
    Ok(profile)
}

fn extension(namespace: &str) -> Result<Value> {
    signed(
        json!({
            "schema_version": 1,
            "contract": "ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V1",
            "semantic_store_id": namespace,
            "base_profile_fingerprint": PROFILE_DIGEST,
            "file_source_extensions": [{
                "family": "QUALIFICATION_DECISION", "owner": "strategy/qualification-decisions",
                "source_schema_version": 1, "enumeration_contract_version": 2,
            }],
        }),
        "extension_fingerprint",
        None,
    )
}

enum Qualification {
    Research,
    Sim,
    Manual,
}

fn qualification_policy(policy: Qualification) -> Result<Value> {
    let (id, gate, criteria) = match policy {
        Qualification::Sim => (
            "experimental-sim",
            "BACKTEST_TO_SIM",
            json!([
                {"criterion_id":"close-curve-point-count","evidence_kind":"BACKTEST_EVIDENCE","metric":"backtest.close_curve_point_count","comparison":"GE","threshold":"1"},
                {"criterion_id":"execution-completed","evidence_kind":"BACKTEST_EVIDENCE","metric":"backtest.execution_completed","comparison":"EQ","threshold":"1"},
            ]),
        ),
        Qualification::Research => (
            "experimental-backtest",
            "RESEARCH_TO_BACKTEST",
            json!([
                {"criterion_id":"calculation-count","evidence_kind":"RESEARCH_RESULT","metric":"research.calculation_result_count","comparison":"GE","threshold":"1"},
                {"criterion_id":"statistics-count","evidence_kind":"RESEARCH_RESULT","metric":"research.statistics_result_count","comparison":"GE","threshold":"2"},
            ]),
        ),
        Qualification::Manual => (
            "manual-backtest",
            "MANUAL_STRATEGY_TO_BACKTEST",
            json!([{
                "criterion_id":"execution-validation-passed", "evidence_kind":"STRATEGY_VALIDATION",
                "metric":"strategy.execution_validation_passed","comparison":"EQ","threshold":"1",
            }]),
        ),
    };
    signed(
        json!({
            "schema_version":1, "policy_id":id, "policy_version":"1", "gate":gate,
            "missing_evidence_behavior":"FAIL", "aggregation":"ALL", "criteria":criteria,
        }),
        "policy_fingerprint",
        Some("onlyalpha.strategy.qualification-policy"),
    )
}

pub(super) fn verify_manual_policy_record(policy: &Value) -> Result<()> {
    if *policy == qualification_policy(Qualification::Manual)? {
        Ok(())
    } else {
        Err(Error::Invalid)
    }
}

fn manual_extension(namespace: &str, policy: &Value) -> Result<Value> {
    signed(
        json!({
            "schema_version":2, "contract":"ONLYALPHA_STRATEGY_RESEARCH_OWNER_EXTENSION_V2",
            "semantic_store_id":namespace, "base_profile_fingerprint":PROFILE_DIGEST,
            "v1_extension_fingerprint":extension(namespace)?["extension_fingerprint"],
            "policy_fingerprint":policy["policy_fingerprint"],
            "postgres_source_extensions":[{
                "family":MANUAL_FAMILY, "owner":"public.qualification_command_admission",
                "source_schema_version":2, "enumeration_contract_version":3,
            }],
        }),
        "extension_fingerprint",
        None,
    )
}

fn require_manual_policy(version: &Directory, expected: &Value) -> Result<()> {
    if version.names()? != ["manifest.json"] || version.read("manifest.json")? != *expected {
        return Err(Error::Invalid);
    }
    Ok(())
}

pub(super) fn verify_manual(research: &Directory, namespace: &str) -> Result<Value> {
    verify_extension(research, namespace)?;
    let marker = research
        .read(MANUAL_EXTENSION)
        .map_err(|error| match error {
            Error::Missing => Error::MissingExtension,
            other => other,
        })?;
    let policy = qualification_policy(Qualification::Manual)?;
    if marker != manual_extension(namespace, &policy)? {
        return Err(Error::Invalid);
    }
    let owner = research.nested(MANUAL_PARENT)?.child("manual-backtest")?;
    if owner.names()? != ["1"] {
        return Err(Error::Invalid);
    }
    require_manual_policy(&owner.child("1")?, &policy)?;
    Ok(policy)
}

/// Only the explicit extension operator can resume this deterministic stage.
/// Never repair a published directory or replace a conflicting staged record.
pub(super) fn stage_manual(research: &Directory, namespace: &str) -> Result<()> {
    let policy = qualification_policy(Qualification::Manual)?;
    let expected = manual_extension(namespace, &policy)?;
    let staged = match research.read(MANUAL_STAGE) {
        Ok(marker) if marker == expected => true,
        Ok(_) => return Err(Error::Conflict),
        Err(Error::Missing) => false,
        Err(error) => return Err(error),
    };
    let policies = research.nested(MANUAL_PARENT)?;
    let owner = if staged {
        policies.child("manual-backtest")?
    } else {
        policies.create_child("manual-backtest", false)?
    };
    match owner.names()?.as_slice() {
        [version] if version == "1" => {}
        names if !staged && (names.is_empty() || names == [MANUAL_POLICY_STAGE]) => {
            let stage = owner.create_child(MANUAL_POLICY_STAGE, names.is_empty())?;
            if stage.names()?.is_empty() {
                stage.write_new("manifest.json", &policy)?;
            }
            require_manual_policy(&stage, &policy)?;
            stage.sync()?;
            owner.rename_new(MANUAL_POLICY_STAGE, "1")?;
        }
        _ => return Err(Error::Conflict),
    }
    let version = owner.child("1")?;
    require_manual_policy(&version, &policy)?;
    version.sync()?;
    if !staged {
        research.write_new(MANUAL_STAGE, &expected)?;
    }
    research.sync()
}

pub(super) fn publish_manual(research: &Directory, namespace: &str) -> Result<()> {
    verify_base(research, namespace)?;
    verify_extension(research, namespace)?;
    let policy = qualification_policy(Qualification::Manual)?;
    require_manual_policy(
        &research
            .nested(MANUAL_PARENT)?
            .nested(&["manual-backtest", "1"])?,
        &policy,
    )?;
    if research.read(MANUAL_STAGE)? != manual_extension(namespace, &policy)? {
        return Err(Error::Conflict);
    }
    research.rename_new(MANUAL_STAGE, MANUAL_EXTENSION)?;
    verify_manual(research, namespace).map_err(|_| Error::OutcomeUnknown)?;
    Ok(())
}

pub(super) fn initialize(root: &Path, namespace: &str) -> Result<()> {
    let parent = Directory::open(root)?;
    match parent.child("research") {
        Ok(research) => {
            verify_base(&research, namespace)?;
            return parent.sync();
        }
        Err(Error::Missing) => {}
        Err(error) => return Err(error),
    }
    let stage_name = format!(".research-initialization-{}", random_hex()?);
    let stage = parent.create_child(&stage_name, true)?;
    stage.write_new(STORE, &json!({"schema_version": 1, "store_id": namespace}))?;
    stage.write_new(PROFILE, &profile()?)?;
    stage
        .create_nested(&["novelty-policies", "onlyalpha.factor-research"])?
        .put("1", "manifest.json", &policy()?)?;
    for (_, path, _) in SOURCES {
        match stage.child(path) {
            Ok(_) => {}
            Err(Error::Missing) => {
                initialize_source(&stage.create_child(path, true)?, &["sha256"])?
            }
            Err(error) => return Err(error),
        }
    }
    for path in EVIDENCE_AUXILIARY {
        initialize_source(&stage.create_child(path, true)?, &["sha256"])?;
    }
    let artifacts = stage.create_child("artifacts", true)?;
    artifacts.create_lock(SOURCE_LOCK)?;
    stage.create_nested(TS_ARTIFACTS)?;
    for path in [
        &["datasets", "sha256"][..],
        &["datasets", "materializations", "sha256"],
        &["dataset-economic-bindings"],
        &["experiment-memory"],
        &["novelty-decision-groups"],
        &["novelty-decisions"],
        &["novelty-decision-authority-locks"],
    ] {
        stage.create_nested(path)?;
    }
    verify_base(&stage, namespace)?;
    parent.rename_new(&stage_name, "research")?;
    verify_base(
        &parent
            .child("research")
            .map_err(|_| Error::OutcomeUnknown)?,
        namespace,
    )
    .map_err(|_| Error::OutcomeUnknown)
}

fn initialize_source(directory: &Directory, layout: &[&str]) -> Result<()> {
    directory.create_lock(SOURCE_LOCK)?;
    directory.create_nested(layout)?;
    directory.sync()
}

fn provision_source(parent: &Directory, name: &str, layout: &[&str]) -> Result<Directory> {
    match parent.child(name) {
        Ok(directory) => {
            directory.verify_lock(SOURCE_LOCK)?;
            directory.nested(layout)?;
            return Ok(directory);
        }
        Err(Error::Missing) => {}
        Err(error) => return Err(error),
    }
    // Partial creation remains unpublished and is never adopted as history.
    let stage_name = format!(".stage-{}", random_hex()?);
    let stage = parent.create_child(&stage_name, true)?;
    initialize_source(&stage, layout)?;
    parent.rename_new(&stage_name, name)?;
    parent.child(name)
}

pub(super) fn extend(root: &Path, namespace: &str) -> Result<()> {
    let research = Directory::open(root)?.child("research")?;
    verify_base(&research, namespace)?;
    match research.read(EXTENSION) {
        Ok(_) => {
            verify_extension(&research, namespace)?;
            let legacy = research
                .child(LEGACY_QUALIFICATION)?
                .lock(SOURCE_LOCK, false)?;
            let active = research
                .nested(ACTIVE_QUALIFICATION)?
                .lock(SOURCE_LOCK, false)?;
            require_empty_source(&legacy)?;
            return require_empty_source(&active);
        }
        Err(Error::Missing) => {}
        Err(error) => return Err(error),
    }
    for name in [MANUAL_EXTENSION, MANUAL_STAGE] {
        match research.read(name) {
            Ok(_) => return Err(Error::MissingExtension),
            Err(Error::Missing) => {}
            Err(error) => return Err(error),
        }
    }
    let legacy = research
        .child(LEGACY_QUALIFICATION)?
        .lock(SOURCE_LOCK, false)?;
    require_empty_source(&legacy)?;
    let strategy = research.create_child("strategy", false)?;
    let qualification = provision_source(&strategy, "qualification-decisions", &["sha256"])?;
    provision_source(&research, "calculation-equivalence", EQUIVALENCE)?;
    research.create_nested(STRATEGY_ARTIFACTS)?;
    let canonical = qualification.lock(SOURCE_LOCK, false)?;
    require_empty_source(&canonical)?;
    let policies = strategy.create_child("qualification-policies", false)?;
    policies.create_child("experimental-backtest", false)?.put(
        "1",
        "manifest.json",
        &qualification_policy(Qualification::Research)?,
    )?;
    policies.create_child("experimental-sim", false)?.put(
        "1",
        "manifest.json",
        &qualification_policy(Qualification::Sim)?,
    )?;
    let name = format!(".stage-{}", random_hex()?);
    research.write_new(&name, &extension(namespace)?)?;
    require_empty_source(&legacy)?;
    require_empty_source(&canonical)?;
    research.rename_new(&name, EXTENSION)?;
    verify_extension(&research, namespace).map_err(|_| Error::OutcomeUnknown)
}

pub(super) fn verify_base(research: &Directory, namespace: &str) -> Result<()> {
    if !crate::storage::uuid4(namespace)
        || research.read(STORE)? != json!({"schema_version": 1, "store_id": namespace})
        || research.read(PROFILE)? != profile()?
        || research.nested(POLICY_ROOT)?.read("manifest.json")? != policy()?
    {
        return Err(Error::Invalid);
    }
    for (_, path, _) in SOURCES {
        inspect_owner(research, path, &["sha256"])?;
    }
    for path in EVIDENCE_AUXILIARY {
        inspect_owner(research, path, &["sha256"])?;
    }
    research.child("artifacts")?.verify_lock(SOURCE_LOCK)?;
    research.nested(TS_ARTIFACTS)?;
    Ok(())
}

fn inspect_owner(parent: &Directory, name: &str, layout: &[&str]) -> Result<()> {
    let directory = parent.child(name)?;
    directory.verify_lock(SOURCE_LOCK)?;
    directory.nested(layout)?;
    Ok(())
}

pub(super) fn verify_extension(research: &Directory, namespace: &str) -> Result<()> {
    let marker = research.read(EXTENSION).map_err(|error| match error {
        Error::Missing => Error::MissingExtension,
        other => other,
    })?;
    verify_signed(&marker, "extension_fingerprint", None)?;
    if marker != extension(namespace)?
        || research.nested(QUAL_POLICY_ROOT)?.read("manifest.json")?
            != qualification_policy(Qualification::Research)?
        || research.nested(QUAL_SIM_ROOT)?.read("manifest.json")?
            != qualification_policy(Qualification::Sim)?
    {
        return Err(Error::Invalid);
    }
    research
        .nested(ACTIVE_QUALIFICATION)?
        .verify_lock(SOURCE_LOCK)?;
    research.nested(ACTIVE_QUALIFICATION)?.child("sha256")?;
    inspect_owner(research, "calculation-equivalence", EQUIVALENCE)?;
    research.nested(STRATEGY_ARTIFACTS)?;
    Ok(())
}

pub(super) fn source_paths() -> [&'static [&'static str]; 6] {
    [
        &["agent-provenance"],
        QUALIFICATION_PATHS[0],
        &["results"],
        &["search-provenance"],
        &["statistics-results"],
        QUALIFICATION_PATHS[1],
    ]
}

pub(super) fn source_for(family: &str, version: u64) -> Result<(&'static str, u64)> {
    for (candidate, path, schema) in SOURCES {
        if candidate == family && family != MANUAL_FAMILY {
            return (version == 1)
                .then_some((path, schema))
                .ok_or(Error::Invalid);
        }
    }
    Err(Error::Invalid)
}

/// An unsupported retained fact must block absence, including malformed or
/// unrecognized inventory. Staging leaves are validated and ignored.
pub(super) fn require_empty_source(lock: &Barrier) -> Result<()> {
    lock.verify()?;
    let owner = &lock.directory;
    for name in owner.names()? {
        match name.as_str() {
            SOURCE_LOCK => {}
            "closed-cuts" | ".immutable-json-staging" | "sha256" => {
                owner.child(&name)?;
            }
            _ => return Err(Error::Unavailable),
        }
    }
    let content = owner.child("sha256")?;
    let mut remaining = super::MAX_ENTRIES;
    for prefix in content.names()? {
        if prefix.len() != 2 || !prefix.bytes().all(super::is_lower_hex) {
            return Err(Error::Invalid);
        }
        let branch = content.child(&prefix)?;
        for entry in branch.names()? {
            remaining = remaining.checked_sub(1).ok_or(Error::Unavailable)?;
            let is_stage = entry
                .strip_prefix(".stage-")
                .is_some_and(|id| id.len() == 32 && id.bytes().all(super::is_lower_hex));
            if !is_stage {
                // Stage 3.2 owns live operational history. Semantic evidence
                // with no active exact reader remains unavailable.
                return Err(Error::Unavailable);
            }
            branch.child(&entry)?;
        }
    }
    lock.verify()
}
