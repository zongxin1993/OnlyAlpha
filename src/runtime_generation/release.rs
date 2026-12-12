//! Deployment-owned release selection for the Backtest preparation profile.
use onlyalpha_domain::market::OnlyBar;
use onlyalpha_json::{Value, json};
use onlyalpha_wasm_host::market_history::Window;

use super::{
    Access, Error, Journal, LIMIT, LoadedRuntime, Result, RuntimeGenerations, canonical_line,
    checked_digest, market_rules::RuleOriginals, parse_line, require_digest, signed, text,
    verify_installed, verify_retained_native,
};

pub(crate) const BACKTEST_PROFILE: &str = "BTC_SPOT_NEXT_OPEN_BACKTEST_V1";
const FINGERPRINT: &str = "release_manifest_fingerprint";
const DIRECTORY: &[&str] = &["backtest-release-manifests"];

fn manifest(namespace: &str, installed: &Value, rule: Option<&Value>) -> Result<Value> {
    let image = &installed["loaded_image"];
    let mut record = json!({
        "schema_version": 1,
        "contract": "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V1",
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
        "validation_evidence_fingerprint": installed["validation_evidence_fingerprint"]
    });
    if let Some(binding) = rule {
        record["schema_version"] = 2.into();
        record["contract"] = "ONLYALPHA_LOCAL_BACKTEST_RELEASE_V2".into();
        record["market_rule"] = binding.clone();
    }
    signed(record, FINGERPRINT)
}

fn read_release(journal: &Journal, fingerprint: &str) -> Result<Value> {
    require_digest(fingerprint)?;
    let directory = journal.directory().open_path(DIRECTORY, false)?;
    let bytes = directory.read(&format!("{fingerprint}.json"), Access::Record, LIMIT)?;
    let release = parse_line(&bytes)?;
    if checked_digest(&release, FINGERPRINT)? != fingerprint {
        return Err(Error::Corrupt);
    }
    Ok(release)
}

impl RuntimeGenerations {
    /// The deployment adapter checks the issuer before entering this publication boundary.
    pub(super) fn issue_backtest_release(&self, generation: &str) -> Result<BacktestReleaseHold> {
        require_digest(generation)?;
        let journal = self.journal(true)?;
        journal
            .history()
            .require_activation_candidate_or_active(generation)?;
        let loaded = LoadedRuntime::capture()?;
        if loaded.manifest["runtime_generation_fingerprint"] != generation {
            return Err(Error::WrongImage);
        }
        verify_installed(&journal, &loaded)?;
        let rules = RuleOriginals::selected(&self.namespace)?;
        let release = manifest(&self.namespace, &loaded.installed, Some(&rules.binding))?;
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
    ) -> Result<(Value, Option<RuleOriginals>)> {
        let release = read_release(journal, fingerprint)?;
        let generation = text(&release, "runtime_generation_fingerprint")?;
        require_digest(generation)?;
        if !journal.history().contains_generation(generation) {
            return Err(Error::Missing);
        }
        let original = verify_retained_native(journal, generation)?;
        let rules = match release["schema_version"].as_u64() {
            Some(1) => None,
            Some(2) => Some(RuleOriginals::reopen(journal, &release["market_rule"])?),
            _ => return Err(Error::Corrupt),
        };
        if release
            != manifest(
                &self.namespace,
                &original,
                rules.as_ref().map(|r| &r.binding),
            )?
        {
            return Err(Error::Corrupt);
        }
        journal.verify()?;
        Ok((release, rules))
    }

    pub(super) fn observe_backtest_release(&self, fingerprint: &str) -> Result<Value> {
        self.historical_release(&self.journal(false)?, fingerprint)
            .map(|(release, _)| release)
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
    ) -> Result<Value> {
        let journal = self.journal(false)?;
        let (_, rules) = self.historical_release(&journal, fingerprint)?;
        let mut rules = rules.ok_or(Error::RuleInstallation)?;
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
        Ok(result)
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
        if release["schema_version"] != 2 {
            return Err(Error::RuleInstallation);
        }
        let rules = RuleOriginals::reopen(&journal, &release["market_rule"])?;
        if release != manifest(&self.namespace, &loaded.installed, Some(&rules.binding))? {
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
