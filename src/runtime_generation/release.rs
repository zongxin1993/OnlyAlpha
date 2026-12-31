//! Deployment-owned release selection for the Backtest preparation profile.
use onlyalpha_domain::market::OnlyBar;
use onlyalpha_json::{Value, json};
use onlyalpha_wasm_host::{market_history::Window, spot_market::SpotMarket};

use super::minute::{self, MinuteRules, Profile};
use super::{
    Access, Directory, Error, Journal, LIMIT, LoadedRuntime, Result, RuntimeGenerations,
    canonical_line, checked_digest, digest, exact_fields, market_rules::RuleOriginals, parse_line,
    require_digest, signed, text, verify_installed, verify_retained_native,
};
use crate::{
    admission::{RunCommandKind, semantic_root},
    storage::{AuthoritySession, PostgresSettings},
};

pub(crate) const BACKTEST_PROFILE: &str = "BTC_SPOT_NEXT_OPEN_BACKTEST_V1";
const FINGERPRINT: &str = "release_manifest_fingerprint";
const DIRECTORY: &[&str] = &["backtest-release-manifests"];

pub(super) const CONTRACT: &str = "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V3";

pub(super) fn release_profile(release: &Value) -> Result<&str> {
    let profile = text(release, "profile")?;
    match (
        release["schema_version"].as_u64(),
        text(release, "contract")?,
    ) {
        (Some(3), CONTRACT) if profile == BACKTEST_PROFILE => Ok(profile),
        (Some(4), minute::CONTRACT) => {
            let selected = Profile::parse(profile).map_err(|_| Error::Corrupt)?;
            if release["execution_contract"] != selected.contract()
                || release["market"] != selected.market()
            {
                return Err(Error::Corrupt);
            }
            Ok(profile)
        }
        _ => Err(Error::Corrupt),
    }
}

enum ReleaseUse {
    Observe,
    Execute,
}

enum Rules {
    NextOpen(Box<RuleOriginals>),
    Minute(Box<MinuteRules>),
}

impl Rules {
    fn reopen(journal: &Journal, release: &Value, installed: &Value) -> Result<Self> {
        let profile = release_profile(release)?;
        let evidence = super::native::verified_backtest_probe(profile, installed)?;
        if profile == BACKTEST_PROFILE {
            Ok(Self::NextOpen(Box::new(RuleOriginals::reopen(
                journal, release,
            )?)))
        } else {
            Ok(Self::Minute(Box::new(MinuteRules::reopen(
                journal, release, evidence,
            )?)))
        }
    }

    fn manifest(&self, namespace: &str, installed: &Value) -> Result<Value> {
        match self {
            Self::NextOpen(rules) => manifest(namespace, installed, rules),
            Self::Minute(rules) => rules.manifest(namespace, installed),
        }
    }

    fn verify(&self, journal: &Journal) -> Result<()> {
        match self {
            Self::NextOpen(rules) => rules.verify(journal),
            Self::Minute(rules) => rules.verify(journal),
        }
    }
}

/// Recreate V3 after the caller has verified the installation for its purpose.
/// The release format itself cannot select an execution adapter.
fn manifest(namespace: &str, installed: &Value, rules: &RuleOriginals) -> Result<Value> {
    let image = &installed["loaded_image"];
    let (market, simulation) = rules.execution_binding();
    let record = json!({
        "schema_version": 3,
        "contract": CONTRACT,
        "purpose": "BACKTEST_PREPARATION",
        "profile": BACKTEST_PROFILE,
        "semantic_store_id": namespace,
        "artifact_manifest_fingerprint": installed["artifact_manifest_fingerprint"],
        "artifact_sha256": image["artifact_sha256"],
        "artifact_size": image["artifact_size"],
        "target": image["target"],
        "version": image["version"],
        "runtime_generation_fingerprint": installed["runtime_generation_fingerprint"],
        "installed_proof_fingerprint": installed["installed_proof_fingerprint"],
        "validation_evidence_fingerprint": installed["validation_evidence_fingerprint"],
        "market_rule": rules.binding,
        "execution_market": market,
        "execution_market_sha256": digest(market)?,
        "simulation": simulation,
        "simulation_sha256": digest(simulation)?
    });
    signed(record, FINGERPRINT)
}

fn read_release(journal: &Journal, fingerprint: &str) -> Result<Value> {
    require_digest(fingerprint)?;
    let directory = journal.directory().open_path(DIRECTORY, false)?;
    let bytes = directory.read(&format!("{fingerprint}.json"), Access::Record, LIMIT)?;
    let release = parse_line(&bytes)?;
    release_profile(&release)?;
    if !release["market_rule"].is_object()
        || !release["execution_market"]["installation"].is_object()
        || !release["simulation"].is_object()
        || release["execution_market_sha256"] != digest(&release["execution_market"])?
        || release["simulation_sha256"] != digest(&release["simulation"])?
        || checked_digest(&release, FINGERPRINT)? != fingerprint
    {
        return Err(Error::Corrupt);
    }
    Ok(release)
}

fn active_generation<'a>(active: Option<&str>, manifest: &'a Value) -> Result<&'a str> {
    let active = active.ok_or(Error::NotReady)?;
    let generation = text(manifest, "runtime_generation_fingerprint")?;
    if generation != active {
        return Err(Error::WrongImage);
    }
    Ok(generation)
}

fn active_image(journal: &Journal) -> Result<LoadedRuntime> {
    let loaded = LoadedRuntime::capture()?;
    active_generation(journal.history().active(), &loaded.manifest)?;
    verify_installed(journal, &loaded)?;
    Ok(loaded)
}

fn discovery_result(generation: &str, release: Option<&Value>) -> Result<Value> {
    let pin = if let Some(release) = release {
        if release["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        Some(checked_digest(release, FINGERPRINT)?)
    } else {
        None
    };
    Ok(json!({"runtime_generation_fingerprint":generation, "release_manifest_fingerprint":pin}))
}

/// 仅发现可用于新请求的身份。既不预留工作，也不替代提交时的再次核对。
pub(crate) async fn discover(settings: &PostgresSettings, profile: Option<&str>) -> Result<Value> {
    if let Some(profile) = profile.filter(|p| *p != BACKTEST_PROFILE) {
        Profile::parse(profile)?;
    }
    super::require_business_view()?;
    super::diagnostic::primary()?;
    let root = semantic_root().map_err(|_| Error::Missing)?;
    let owner = RuntimeGenerations::open(&root, settings.semantic_store())?;
    let mut session = AuthoritySession::connect(settings).await?;
    // 激活与签发均须取得排它锁。先持有共享锁，再在同一只读快照定位清单并复核签发。
    let journal = owner.journal(false)?;
    let loaded = active_image(&journal)?;
    let generation = text(&loaded.manifest, "runtime_generation_fingerprint")?;
    let hold = session
        .control_snapshot(async |tx| {
            let Some(profile) = profile else {
                loaded.require_execution(RunCommandKind::Research)?;
                journal.verify()?;
                return Ok::<_, Error>(None);
            };
            let pin = super::deployment::issued_candidate(tx, generation, profile).await?;
            let hold = owner.hold_verified_release(journal, &loaded, &pin, profile)?;
            super::require_issued(tx, hold.manifest()).await?;
            Ok(Some(hold))
        })
        .await?;
    if let Some(hold) = &hold {
        hold.verify()?;
    }
    discovery_result(generation, hold.as_ref().map(BacktestReleaseHold::manifest))
}

impl RuntimeGenerations {
    /// Select the immutable bytes before acquiring the database lock by digest.
    /// Nothing is issued until hold_for_issue has verified the actual installation.
    pub(super) fn select_backtest_release(
        &self,
        generation: &str,
        deployment: &Directory,
        minute: Option<Profile>,
    ) -> Result<ReleaseSelection> {
        super::diagnostic::backtest_issuer()?;
        require_digest(generation)?;
        let loaded = LoadedRuntime::capture()?;
        if loaded.manifest["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        let profile = minute.map_or(BACKTEST_PROFILE, Profile::name);
        loaded.require_backtest_execution(profile)?;
        let rules = match minute {
            None => Rules::NextOpen(Box::new(RuleOriginals::selected(
                &self.namespace,
                deployment,
            )?)),
            Some(profile) => {
                deployment.require_private()?;
                Rules::Minute(Box::new(MinuteRules::selected(profile)?))
            }
        };
        let release = rules.manifest(&self.namespace, &loaded.installed)?;
        Ok(ReleaseSelection {
            loaded,
            release,
            rules,
        })
    }

    pub(super) fn hold_for_issue(&self, selected: ReleaseSelection) -> Result<BacktestReleaseHold> {
        let ReleaseSelection {
            loaded,
            release,
            rules,
        } = selected;
        let journal = self.journal(true)?;
        journal
            .history()
            .require_activation_candidate_or_active(text(
                &loaded.manifest,
                "runtime_generation_fingerprint",
            )?)?;
        verify_installed(&journal, &loaded)?;
        Ok(BacktestReleaseHold {
            journal,
            release,
            rules,
        })
    }

    fn historical_release(
        &self,
        journal: &Journal,
        fingerprint: &str,
        purpose: ReleaseUse,
    ) -> Result<(Value, Value, Rules)> {
        let release = read_release(journal, fingerprint)?;
        let generation = text(&release, "runtime_generation_fingerprint")?;
        require_digest(generation)?;
        if !journal.history().contains_generation(generation) {
            return Err(Error::Missing);
        }
        let original = verify_retained_native(journal, generation)?;
        // 只有 V4 原件查证不装配市场组件。V3 重开会加载组件，沿用原校验。
        let profile = release_profile(&release)?;
        if (matches!(purpose, ReleaseUse::Execute) || profile == BACKTEST_PROFILE)
            && !super::backtest_execution_advertised(profile, &original)?
        {
            return Err(Error::RuleInstallation);
        }
        let rules = Rules::reopen(journal, &release, &original)?;
        if release != rules.manifest(&self.namespace, &original)? {
            return Err(Error::Corrupt);
        }
        journal.verify()?;
        Ok((release, original, rules))
    }

    /// Historical callers can verify this installation and the original binding,
    /// including after release. This observation never installs the old image.
    pub(crate) async fn historical_callback(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        accepted: &Value,
        binding: &Value,
    ) -> Result<(Value, Value)> {
        let input = &accepted["input"];
        let generation = text(input, "expected_active_generation")?;
        let journal = self.journal(false)?;
        let work = text(accepted, "runtime_work_id")?;
        journal.history().release_receipt(
            RunCommandKind::Backtest,
            work,
            text(accepted, "owner")?,
            generation,
        )?;
        let (release, installed, rules) =
            self.historical_release(&journal, text(input, FINGERPRINT)?, ReleaseUse::Observe)?;
        if journal.history().binding(work) != Some(binding)
            || release["runtime_generation_fingerprint"] != generation
            || release["profile"] != input["profile"]
            || accepted["semantic_store_id"] != self.namespace
        {
            return Err(Error::WorkBindingConflict);
        }
        rules.verify(&journal)?;
        journal.verify()?;
        drop(journal);
        super::deployment::verify_recorded_issuance(tx, &self.namespace, &release, None).await?;
        Ok((installed, release))
    }

    /// Preparation and execution may only assemble the current adapter with
    /// its own callback. A release observed for a receipt confers no such right.
    pub(crate) fn spot_originals(
        &self,
        fingerprint: &str,
        generation: &str,
        callback: &Value,
    ) -> Result<(Value, [Vec<u8>; 4])> {
        self.rule_originals(fingerprint, generation, callback, false)
    }

    pub(crate) fn minute_originals(
        &self,
        fingerprint: &str,
        generation: &str,
        callback: &Value,
    ) -> Result<(Value, [Vec<u8>; 4])> {
        self.rule_originals(fingerprint, generation, callback, true)
    }

    fn rule_originals(
        &self,
        fingerprint: &str,
        generation: &str,
        callback: &Value,
        minute: bool,
    ) -> Result<(Value, [Vec<u8>; 4])> {
        let journal = self.journal(false)?;
        let (release, installed, rules) =
            self.historical_release(&journal, fingerprint, ReleaseUse::Execute)?;
        if release["runtime_generation_fingerprint"] != generation
            || release["artifact_sha256"] != callback["executable_sha256"]
            || (minute
                && !super::minute::permits_minute_callback(&release, &callback["entry_point"]))
            || installed["catalog"]["catalog_generation_fingerprint"]
                != callback["catalog_generation_fingerprint"]
        {
            return Err(Error::WrongImage);
        }
        rules.verify(&journal)?;
        journal.verify()?;
        let objects = match rules {
            Rules::NextOpen(rules) if !minute => rules.into_objects(),
            Rules::Minute(rules) if minute => rules.into_objects(),
            _ => return Err(Error::CommandConflict),
        };
        Ok((release, objects))
    }

    pub(crate) fn observe_backtest_release(&self, fingerprint: &str) -> Result<Value> {
        self.historical_release(&self.journal(false)?, fingerprint, ReleaseUse::Observe)
            .map(|(release, _, _)| release)
    }

    /// Call only with the release and sealed bars identified by the authenticated original preparation.
    pub(crate) fn validate_backtest_bars(
        &self,
        fingerprint: &str,
        instrument: &str,
        period_minutes: u16,
        interval_ns: std::ops::Range<i64>,
        bars: &crate::market_source::RecordedInput,
        model: Option<&Value>,
    ) -> Result<(Value, Value)> {
        let journal = self.journal(false)?;
        let (release, _, mut rules) =
            self.historical_release(&journal, fingerprint, ReleaseUse::Execute)?;
        let window = Window {
            instrument: instrument.into(),
            minutes: period_minutes,
            start_ns: interval_ns.start,
            end_ns: interval_ns.end,
        };
        use crate::market_source::RecordedInput;
        let result = match (&mut rules, bars) {
            (Rules::NextOpen(rules), RecordedInput::Flat(bars)) => {
                rules.validate(fingerprint, window, bars)?
            }
            (Rules::Minute(rules), RecordedInput::Minute { pages, count }) => {
                let bars = crate::worker::minute::decode_bars(pages, *count, None)?;
                rules.validate(
                    fingerprint,
                    window,
                    *count,
                    bars,
                    model.ok_or(Error::Invalid)?,
                )?
            }
            _ => return Err(Error::Invalid),
        };
        rules.verify(&journal)?;
        journal.verify()?;
        Ok((release, result))
    }

    /// Reconstruct the same two components from a private, bounded handoff.
    /// The supervisor separately authenticates the original issuance and pins
    /// this fingerprint and Generation to the exact admitted work.
    pub(crate) fn restore_backtest_market(
        release: &Value,
        objects: [Vec<u8>; 4],
        bars: &[OnlyBar],
        validation: &Value,
    ) -> Result<SpotMarket> {
        exact_fields(
            release,
            &[
                "schema_version",
                "contract",
                "purpose",
                "profile",
                "semantic_store_id",
                "artifact_manifest_fingerprint",
                "artifact_sha256",
                "artifact_size",
                "target",
                "version",
                "runtime_generation_fingerprint",
                "installed_proof_fingerprint",
                "validation_evidence_fingerprint",
                "market_rule",
                "execution_market",
                "execution_market_sha256",
                "simulation",
                "simulation_sha256",
                FINGERPRINT,
            ],
        )?;
        let fingerprint = checked_digest(release, FINGERPRINT)?;
        if release["schema_version"] != 3
            || release["contract"] != CONTRACT
            || release["profile"] != BACKTEST_PROFILE
            || release["purpose"] != "BACKTEST_PREPARATION"
            || release["execution_market_sha256"] != digest(&release["execution_market"])?
            || release["simulation_sha256"] != digest(&release["simulation"])?
            || validation["status"] != "PASSED"
            || validation[FINGERPRINT] != fingerprint
        {
            return Err(Error::Corrupt);
        }
        let mut rules = RuleOriginals::restore(release, objects)?;
        let request = Window {
            instrument: text(&rules.binding, "instrument")?.to_owned(),
            minutes: 1,
            start_ns: validation["start_ns"].as_i64().ok_or(Error::Corrupt)?,
            end_ns: validation["end_ns"].as_i64().ok_or(Error::Corrupt)?,
        };
        if rules.validate(fingerprint, request, bars)? != *validation {
            return Err(Error::Corrupt);
        }
        Ok(rules.into_market())
    }

    /// The caller retains the shared lifecycle lock through the database commit.
    pub(crate) fn hold_backtest_release_for_profile(
        &self,
        fingerprint: &str,
        expected: &str,
        profile: &str,
    ) -> Result<BacktestReleaseHold> {
        require_digest(expected)?;
        let journal = self.journal(false)?;
        if journal.history().active() != Some(expected) {
            return Err(Error::ActivationConflict);
        }
        let loaded = active_image(&journal)?;
        self.hold_verified_release(journal, &loaded, fingerprint, profile)
    }

    fn hold_verified_release(
        &self,
        journal: Journal,
        loaded: &LoadedRuntime,
        fingerprint: &str,
        profile: &str,
    ) -> Result<BacktestReleaseHold> {
        let release = read_release(&journal, fingerprint)?;
        if release_profile(&release)? != profile {
            return Err(Error::CommandConflict);
        }
        loaded.require_backtest_execution(profile)?;
        let rules = Rules::reopen(&journal, &release, &loaded.installed)?;
        if release != rules.manifest(&self.namespace, &loaded.installed)? {
            return Err(Error::CommandConflict);
        }
        let hold = BacktestReleaseHold {
            journal,
            release,
            rules,
        };
        hold.verify()?;
        Ok(hold)
    }
}

pub(super) struct ReleaseSelection {
    loaded: LoadedRuntime,
    release: Value,
    rules: Rules,
}

impl ReleaseSelection {
    pub(super) fn fingerprint(&self) -> Result<&str> {
        text(&self.release, FINGERPRINT)
    }
}

pub(crate) struct BacktestReleaseHold {
    journal: Journal,
    release: Value,
    rules: Rules,
}

impl BacktestReleaseHold {
    pub(super) fn publish(&self) -> Result<()> {
        match &self.rules {
            Rules::NextOpen(rules) => rules.publish(&self.journal)?,
            Rules::Minute(rules) => rules.publish(&self.journal)?,
        }
        let name = format!("{}.json", text(&self.release, FINGERPRINT)?);
        let directory = self.journal.directory().open_path(DIRECTORY, true)?;
        directory.put(
            &name,
            &canonical_line(&self.release)?,
            Access::Record,
            LIMIT,
        )?;
        self.verify().map_err(|_| Error::OutcomeUnknown)
    }

    pub(crate) fn manifest(&self) -> &Value {
        &self.release
    }

    pub(crate) fn verify(&self) -> Result<()> {
        self.journal.verify()?;
        self.rules.verify(&self.journal)?;
        let name = format!("{}.json", text(&self.release, FINGERPRINT)?);
        self.journal
            .directory()
            .open_path(DIRECTORY, false)?
            .confirm_record(&name, &canonical_line(&self.release)?)?;
        self.journal.verify()
    }
}

#[cfg(test)]
#[test]
fn discovery_rejects_inactive_or_draining_images() {
    let current = "a".repeat(64);
    let previous = "b".repeat(64);
    let manifest = json!({"runtime_generation_fingerprint":current});
    assert_eq!(active_generation(None, &manifest), Err(Error::NotReady));
    assert_eq!(
        active_generation(Some(&previous), &manifest),
        Err(Error::WrongImage)
    );
    assert_eq!(
        active_generation(Some(&current), &json!({})),
        Err(Error::Corrupt)
    );
    assert_eq!(
        active_generation(Some(&current), &manifest),
        Ok(current.as_str())
    );
}

#[cfg(test)]
#[test]
fn discovery_reports_only_pins_from_the_matching_release() {
    let generation = "a".repeat(64);
    let mut release = signed(
        json!({
            "runtime_generation_fingerprint":generation,
            "semantic_store_id":"private",
            "simulation":{"initial_cash":"1000"}
        }),
        FINGERPRINT,
    )
    .unwrap();
    assert_eq!(
        discovery_result(&generation, None).unwrap(),
        json!({"runtime_generation_fingerprint":generation,"release_manifest_fingerprint":null})
    );
    assert_eq!(
        discovery_result(&generation, Some(&release)).unwrap(),
        json!({"runtime_generation_fingerprint":generation,"release_manifest_fingerprint":release[FINGERPRINT]})
    );
    assert_eq!(
        discovery_result(&"b".repeat(64), Some(&release)),
        Err(Error::WrongImage)
    );
    release["simulation"]["initial_cash"] = json!("2000");
    assert_eq!(
        discovery_result(&generation, Some(&release)),
        Err(Error::Corrupt)
    );
}
