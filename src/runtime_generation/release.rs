//! Deployment-owned release selection for the Backtest preparation profile.
use onlyalpha_domain::market::OnlyBar;
use onlyalpha_json::{Value, json};
use onlyalpha_wasm_host::{market_history::Window, spot_market::SpotMarket};

use super::{
    Access, Directory, Error, Journal, LIMIT, LoadedRuntime, Result, RuntimeGenerations, canonical_line,
    checked_digest, digest, exact_fields, execution_advertised, market_rules::RuleOriginals,
    parse_line, require_digest, signed, text, verify_installed, verify_retained_native,
};
use crate::admission::RunCommandKind;

pub(crate) const BACKTEST_PROFILE: &str = "BTC_SPOT_NEXT_OPEN_BACKTEST_V1";
const FINGERPRINT: &str = "release_manifest_fingerprint";
const DIRECTORY: &[&str] = &["backtest-release-manifests"];

pub(super) const CONTRACT: &str = "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V3";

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
    if release["schema_version"] != 3
        || release["contract"] != CONTRACT
        || !release["market_rule"].is_object()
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

impl RuntimeGenerations {
    /// Select the immutable bytes before acquiring the database lock by digest.
    /// Nothing is issued until hold_for_issue has verified the actual installation.
    pub(super) fn select_backtest_release(
        &self,
        generation: &str,
        deployment: &Directory,
    ) -> Result<ReleaseSelection> {
        super::diagnostic::backtest_issuer()?;
        require_digest(generation)?;
        let loaded = LoadedRuntime::capture()?;
        if loaded.manifest["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        loaded.require_execution(RunCommandKind::Backtest)?;
        let rules = RuleOriginals::selected(&self.namespace, deployment)?;
        let release = manifest(&self.namespace, &loaded.installed, &rules)?;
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
    ) -> Result<(Value, Value, RuleOriginals)> {
        let release = read_release(journal, fingerprint)?;
        let generation = text(&release, "runtime_generation_fingerprint")?;
        require_digest(generation)?;
        if !journal.history().contains_generation(generation) {
            return Err(Error::Missing);
        }
        let original = verify_retained_native(journal, generation)?;
        // The retained Artifact2 and both original probes already agree on
        // these exact, versioned pairs. Input-only images never issued V3.
        if !original["loaded_image"]["execution_capabilities"]
            .as_array()
            .is_some_and(|pairs| pairs.iter().any(|pair| pair["kind"] == "BACKTEST"))
        {
            return Err(Error::RuleInstallation);
        }
        let rules = RuleOriginals::reopen(journal, &release)?;
        if release != manifest(&self.namespace, &original, &rules)? {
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
            self.historical_release(&journal, text(input, FINGERPRINT)?)?;
        if journal.history().binding(work) != Some(binding)
            || release["runtime_generation_fingerprint"] != generation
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
        let journal = self.journal(false)?;
        let (release, installed, rules) = self.historical_release(&journal, fingerprint)?;
        if release["runtime_generation_fingerprint"] != generation
            || release["artifact_sha256"] != callback["executable_sha256"]
            || installed["catalog"]["catalog_generation_fingerprint"]
                != callback["catalog_generation_fingerprint"]
            || !execution_advertised(RunCommandKind::Backtest, &installed)?
        {
            return Err(Error::WrongImage);
        }
        rules.verify(&journal)?;
        journal.verify()?;
        Ok((release, rules.into_objects()))
    }

    pub(crate) fn observe_backtest_release(&self, fingerprint: &str) -> Result<Value> {
        self.historical_release(&self.journal(false)?, fingerprint)
            .map(|(release, _, _)| release)
    }

    /// Call only with the release and sealed bars identified by the authenticated original preparation.
    pub(crate) fn validate_backtest_bars(
        &self,
        fingerprint: &str,
        instrument: &str,
        period_minutes: u16,
        start_ns: i64,
        end_ns: i64,
        bars: &[OnlyBar],
    ) -> Result<(Value, Value)> {
        let journal = self.journal(false)?;
        let (release, _, mut rules) = self.historical_release(&journal, fingerprint)?;
        let result = rules.validate(
            fingerprint,
            Window {
                instrument: instrument.into(),
                minutes: period_minutes,
                start_ns,
                end_ns,
            },
            bars,
        )?;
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
    pub(crate) fn hold_backtest_release(
        &self,
        fingerprint: &str,
        expected: &str,
    ) -> Result<BacktestReleaseHold> {
        require_digest(expected)?;
        let journal = self.journal(false)?;
        if journal.history().active() != Some(expected) {
            return Err(Error::ActivationConflict);
        }
        let loaded = LoadedRuntime::capture()?;
        if loaded.manifest["runtime_generation_fingerprint"] != expected {
            return Err(Error::WrongImage);
        }
        verify_installed(&journal, &loaded)?;
        let release = read_release(&journal, fingerprint)?;
        loaded.require_execution(RunCommandKind::Backtest)?;
        let rules = RuleOriginals::reopen(&journal, &release)?;
        if release != manifest(&self.namespace, &loaded.installed, &rules)? {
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
    rules: RuleOriginals,
}

impl ReleaseSelection {
    pub(super) fn fingerprint(&self) -> Result<&str> {
        text(&self.release, FINGERPRINT)
    }
}

pub(crate) struct BacktestReleaseHold {
    journal: Journal,
    release: Value,
    rules: RuleOriginals,
}

impl BacktestReleaseHold {
    pub(super) fn publish(&self) -> Result<()> {
        self.rules.publish(&self.journal)?;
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
