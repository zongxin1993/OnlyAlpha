//! Reopen the rule installation named by the release, independent of the current deployment choice.
use onlyalpha_domain::{base::OnlyDomainModel, market::OnlyBar};
use onlyalpha_json::{Value, encode_record, json, parse_record};
use onlyalpha_wasm_host::market_history::{
    BAR_BYTES, CONFIG_BYTES, HistoricalMarketRules, PAGE_ROWS, SNAPSHOT_BYTES, WORLD, Window,
};
use onlyalpha_wasm_host::spot_market::SpotMarket;
use sha2::{Digest, Sha256};

use super::{
    Access, BACKTEST_PROFILE, Directory, Error, Journal, Result, exact_fields, hash,
    require_digest, signed, text,
};

pub(super) const ARTIFACT_LIMIT: usize = 16 * 1024 * 1024;
const ORIGINALS: &[&str] = &["backtest-rule-originals"];
const MAX_BARS: usize = 1440;

mod execution;
use execution::ExecutionMarket;

pub(super) struct RuleOriginals {
    artifact: Vec<u8>,
    config: Vec<u8>,
    snapshot: Vec<u8>,
    pub(super) binding: Value,
    rules: HistoricalMarketRules,
    execution: ExecutionMarket,
}

impl RuleOriginals {
    pub(super) fn into_objects(self) -> [Vec<u8>; 4] {
        [
            self.artifact,
            self.config,
            self.snapshot,
            self.execution.artifact,
        ]
    }
    pub(super) fn selected(namespace: &str, root: &Directory) -> Result<Self> {
        root.require_private()?;
        let bytes = root.read("backtest-market-rule.json", Access::Record, 16 * 1024)?;
        let choice = parse_record(&bytes, 16 * 1024).map_err(|_| Error::Invalid)?;
        exact_fields(
            &choice,
            &[
                "schema_version",
                "semantic_store_id",
                "profile",
                "plugin_id",
                "plugin_version",
                "world",
                "artifact_sha256",
                "configuration",
                "snapshot_sha256",
                "execution_market",
                "simulation",
            ],
        )?;
        if choice["schema_version"] != 2
            || choice["semantic_store_id"] != namespace
            || choice["profile"] != BACKTEST_PROFILE
        {
            return Err(Error::Invalid);
        }
        let dir = root.open_path(&["market-rule-inputs"], false)?;
        let installation = &choice["execution_market"];
        Self::bind(
            &choice,
            installation,
            &choice["simulation"],
            [
                original(&dir, &choice, "artifact_sha256", "wasm", ARTIFACT_LIMIT)?,
                encode_record(&choice["configuration"], CONFIG_BYTES)
                    .map_err(|_| Error::Invalid)?,
                original(&dir, &choice, "snapshot_sha256", "json", SNAPSHOT_BYTES)?,
                original(
                    &dir,
                    installation,
                    "artifact_sha256",
                    "wasm",
                    ARTIFACT_LIMIT,
                )?,
            ],
        )
    }

    fn bind(
        choice: &Value,
        installation: &Value,
        simulation: &Value,
        objects: [Vec<u8>; 4],
    ) -> Result<Self> {
        let [artifact, config, snapshot, market] = objects;
        let artifact_sha256 = text(choice, "artifact_sha256")?;
        let plugin = text(choice, "plugin_id")?;
        let version = text(choice, "plugin_version")?;
        if choice["world"] != WORLD
            || artifact.len() > ARTIFACT_LIMIT
            || config.len() > CONFIG_BYTES
            || snapshot.len() > SNAPSHOT_BYTES
            || hash(&artifact) != artifact_sha256
            || hash(&snapshot) != text(choice, "snapshot_sha256")?
            || [plugin, version]
                .iter()
                .any(|s| s.is_empty() || s.len() > 128)
        {
            return Err(Error::Corrupt);
        }
        let rules = HistoricalMarketRules::load(
            &artifact,
            artifact_sha256,
            plugin,
            version,
            &config,
            &snapshot,
        )
        .map_err(|_| Error::RuleInstallation)?;
        let profile = rules.profile();
        let configuration = parse_record(&config, CONFIG_BYTES).map_err(|_| Error::Corrupt)?;
        let binding = json!({
            "plugin_id":plugin,"plugin_version":version,"world":WORLD,"artifact_sha256":artifact_sha256,
            "configuration":configuration,"configuration_sha256":profile.configuration_sha256,
            "snapshot_sha256":profile.snapshot_sha256,"rule_version":profile.rule_version,"market":profile.market,
            "instrument":profile.instrument,"from_ns":profile.from_ns,"until_ns":profile.until_ns,
            "period_minutes":profile.minutes,"basis":profile.basis,"artifact_size":artifact.len(),
        });
        let execution =
            ExecutionMarket::load(installation, simulation, market, &binding, &snapshot)?;
        Ok(Self {
            artifact,
            config,
            snapshot,
            rules,
            binding,
            execution,
        })
    }

    pub(super) fn execution_binding(&self) -> (&Value, &Value) {
        (&self.execution.binding, &self.execution.simulation)
    }

    pub(super) fn into_market(self) -> SpotMarket {
        self.execution.market
    }

    pub(super) fn reopen(journal: &Journal, release: &Value) -> Result<Self> {
        let dir = journal.directory().open_path(ORIGINALS, false)?;
        let binding = &release["market_rule"];
        let history = original(&dir, binding, "artifact_sha256", "wasm", ARTIFACT_LIMIT)?;
        let config = original(
            &dir,
            binding,
            "configuration_sha256",
            "config.json",
            CONFIG_BYTES,
        )?;
        let snapshot = original(
            &dir,
            binding,
            "snapshot_sha256",
            "snapshot.json",
            SNAPSHOT_BYTES,
        )?;
        let execution = original(
            &dir,
            &release["execution_market"]["installation"],
            "artifact_sha256",
            "wasm",
            ARTIFACT_LIMIT,
        )?;
        Self::restore(release, [history, config, snapshot, execution])
    }

    pub(super) fn restore(release: &Value, objects: [Vec<u8>; 4]) -> Result<Self> {
        if release["schema_version"] != 3 {
            return Err(Error::RuleInstallation);
        }
        let [history, _, _, execution] = &objects;
        let binding = &release["market_rule"];
        let market = &release["execution_market"];
        if execution.len() > ARTIFACT_LIMIT
            || binding["artifact_size"] != history.len()
            || market["artifact_size"] != execution.len()
            || market["installation"]["artifact_sha256"] != hash(execution)
        {
            return Err(Error::Corrupt);
        }
        let rules = Self::bind(
            binding,
            &market["installation"],
            &release["simulation"],
            objects,
        )
        .map_err(|_| Error::Corrupt)?;
        if rules.binding != *binding
            || rules.execution_binding() != (market, &release["simulation"])
        {
            return Err(Error::Corrupt);
        }
        Ok(rules)
    }

    fn objects(&self) -> [(&Value, &str, &[u8], usize); 4] {
        [
            (
                &self.binding["artifact_sha256"],
                "wasm",
                &self.artifact,
                ARTIFACT_LIMIT,
            ),
            (
                &self.binding["configuration_sha256"],
                "config.json",
                &self.config,
                CONFIG_BYTES,
            ),
            (
                &self.binding["snapshot_sha256"],
                "snapshot.json",
                &self.snapshot,
                SNAPSHOT_BYTES,
            ),
            (
                &self.execution.binding["installation"]["artifact_sha256"],
                "wasm",
                &self.execution.artifact,
                ARTIFACT_LIMIT,
            ),
        ]
    }

    pub(super) fn publish(&self, journal: &Journal) -> Result<()> {
        let dir = journal.directory().open_path(ORIGINALS, true)?;
        for (digest, suffix, bytes, limit) in self.objects() {
            let name = format!("{}.{suffix}", digest.as_str().ok_or(Error::Corrupt)?);
            dir.put(&name, bytes, Access::Record, limit)?;
        }
        Ok(())
    }

    pub(super) fn verify(&self, journal: &Journal) -> Result<()> {
        let dir = journal.directory().open_path(ORIGINALS, false)?;
        for (digest, suffix, bytes, _) in self.objects() {
            let name = format!("{}.{suffix}", digest.as_str().ok_or(Error::Corrupt)?);
            dir.confirm_record(&name, bytes)?;
        }
        Ok(())
    }

    pub(super) fn validate(
        &mut self,
        fingerprint: &str,
        request: Window,
        bars: &[OnlyBar],
    ) -> Result<Value> {
        let count = bars.len();
        if count == 0
            || count > MAX_BARS
            || request.minutes == 0
            || request.instrument.is_empty()
            || i128::from(request.end_ns) - i128::from(request.start_ns)
                != count as i128 * i128::from(request.minutes) * 60_000_000_000
        {
            return Err(Error::Invalid);
        }
        // Hash the compact JSON array of all canonical bars, including every uninspected field.
        // A rejected page still has an evidence digest for the entire offered input sequence.
        let mut hash = Sha256::new();
        hash.update(b"[");
        let mut violation = None;
        for (page, chunk) in bars.chunks(PAGE_ROWS).enumerate() {
            let offset = page * PAGE_ROWS;
            let mut records = Vec::with_capacity(chunk.len());
            for (row, bar) in chunk.iter().enumerate() {
                if offset + row != 0 {
                    hash.update(b",");
                }
                let bytes = encode_record(&bar.to_record(), BAR_BYTES).map_err(|_| Error::Limit)?;
                hash.update(&bytes);
                records.push(bytes);
            }
            if violation.is_none() {
                violation = self
                    .rules
                    .check_page(&request, offset as u32, &records)
                    .map_err(|_| Error::RuleExecution)?
                    .err();
            }
        }
        hash.update(b"]");
        let bars_sha256: String = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let status = if violation.is_some() {
            "REJECTED"
        } else {
            "PASSED"
        };
        signed(
            json!({
                "schema_version":1,"release_manifest_fingerprint":fingerprint,"rule_binding":self.binding,
                "instrument":request.instrument,"period_minutes":request.minutes,"start_ns":request.start_ns,
                "end_ns":request.end_ns,"bar_count":count,"bars_sha256":bars_sha256,
                "status":status,"violation":violation.map(|reason| json!({"row_index":reason.row,"code":reason.code}))
            }),
            "validation_fingerprint",
        )
    }
}

fn original(
    dir: &Directory,
    binding: &Value,
    field: &str,
    suffix: &str,
    limit: usize,
) -> Result<Vec<u8>> {
    let digest = text(binding, field)?;
    require_digest(digest)?;
    dir.read(&format!("{digest}.{suffix}"), Access::Record, limit)
}
