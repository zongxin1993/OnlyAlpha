//! Evidence from the ELF actually executing this Backend process.

use std::{collections::BTreeMap, fs::File, io::Read, path::Path};

use onlyalpha_calculation::{
    ImplementationArtifact,
    factor_expr::{FactorExpr, TargetExpr},
    native_operators,
};
use onlyalpha_domain::{identifiers::OnlyInstrumentId, time::OnlyTimestamp};
use onlyalpha_json::{Value, json};
use onlyalpha_operators::{
    algebra::Decimal,
    registry::{NUMERIC_POLICY, SEMANTIC_VERSION},
};
use onlyalpha_runtime::{OnlyAlphaRuntime, ResearchPanel, ResearchPlan};

use super::minute::{self, Profile};
use super::{Error, Result, digest, exact_fields, hash, identity, signed, text};
use crate::admission::RunCommandKind;
use crate::worker::spot::{PROBE_SHA256, PROBE_SIZE};

pub(super) const MAX_ELF_BYTES: usize = 256 * 1024 * 1024;
const INPUT: &str = "onlyalpha.research.input-admission/1";
const EXECUTION_PROBE: &str = "ONLYALPHA_NATIVE_RUST_WORKER_PROBE_V1";
const TIME_SERIES: &str = "onlyalpha.research.time-series-execution/1";
const FINITE_SPOT: &str = "onlyalpha.backtest.spot-next-open-execution/2";
const JOBS: [&str; 4] = [
    TIME_SERIES,
    FINITE_SPOT,
    minute::SPOT_CONTRACT,
    minute::USDM_CONTRACT,
];
const DISTRIBUTION: &str = "onlyalpha-backend";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Inspect the loaded Backend image and only the capabilities its probes verified.
pub fn describe_native_runtime() -> Result<Value> {
    Ok(LoadedRuntime::capture()?.installed)
}

/// Check the current adapter's exact pair against the verified probe inventory.
/// This does not authenticate the image or grant admission, claim or dispatch.
/// Only a verified installation and the exact, live work binding can do so.
pub fn execution_advertised(kind: RunCommandKind, descriptor: &Value) -> Result<bool> {
    let contract = match kind {
        RunCommandKind::Research => TIME_SERIES,
        RunCommandKind::Backtest => FINITE_SPOT,
    };
    advertises(descriptor, &execution_capability(contract))
}

/// 只检查声明和原探针是否逐项匹配。正式执行还必须验证原映像、签发清单和作业绑定。
pub fn backtest_execution_advertised(profile: &str, descriptor: &Value) -> Result<bool> {
    advertises(descriptor, &backtest_capability(profile)?)
}

fn backtest_capability(profile: &str) -> Result<Value> {
    Ok(execution_capability(match profile {
        super::BACKTEST_PROFILE => FINITE_SPOT,
        _ => Profile::parse(profile)?.contract(),
    }))
}

/// 仅供已通过 verify_retained_native 或实际映像检查的描述使用。读原探针不产生执行权。
pub(super) fn verified_backtest_probe<'a>(
    profile: &str,
    installed: &'a Value,
) -> Result<&'a Value> {
    let capability = backtest_capability(profile)?;
    installed["tested_core"]["probe"]["executions"]
        .as_array()
        .ok_or(Error::Corrupt)?
        .iter()
        .find(|row| row["capability"] == capability)
        .map(|row| &row["evidence"])
        .ok_or(Error::Missing)
}

fn advertises(descriptor: &Value, wanted: &Value) -> Result<bool> {
    Ok(verified_declarations(descriptor, ProbeSource::Current)?
        .as_array()
        .is_some_and(|entries| entries.contains(wanted)))
}

enum ProbeSource {
    Current,
    Retained,
}

#[derive(Clone, Copy)]
pub(super) struct MarketProbe<'a> {
    pub(super) size: u64,
    pub(super) sha256: &'a str,
}

impl MarketProbe<'_> {
    pub(super) const CURRENT: Self = Self {
        size: PROBE_SIZE as u64,
        sha256: PROBE_SHA256,
    };
}

/// 只有原代际清单绑定的目录和测试闭包可以提供历史探针身份。
/// 此处只查证回执，不给当前映像安装或执行能力。
pub(super) fn retained_declarations(descriptor: &Value, catalog_id: &str) -> Result<Value> {
    let tested = &descriptor["tested_core"];
    if super::checked_digest(&descriptor["catalog"], "catalog_generation_fingerprint")?
        != catalog_id
        || tested["catalog_generation_fingerprint"] != catalog_id
    {
        return Err(Error::Corrupt);
    }
    super::checked_digest(tested, "closure_fingerprint")?;
    verified_declarations(descriptor, ProbeSource::Retained)
}

fn verified_declarations(descriptor: &Value, source: ProbeSource) -> Result<Value> {
    let probe = &descriptor["tested_core"]["probe"];
    let declared = capabilities_for_probe(probe, source)?;
    if descriptor["catalog"]["installed_probe"] != *probe
        || descriptor["loaded_image"]["execution_capabilities"] != declared
    {
        return Err(Error::Corrupt);
    }
    Ok(declared)
}

pub(super) struct LoadedRuntime {
    pub(super) bytes: Vec<u8>,
    pub(super) image_stat: rustix::fs::Stat,
    pub(super) artifact: Value,
    pub(super) manifest: Value,
    pub(super) validation: Value,
    pub(super) installed: Value,
    pub(super) build_handoff: Value,
}

impl LoadedRuntime {
    pub(super) fn capture() -> Result<Self> {
        let target = super::build_evidence::native_target()?;
        let provenance = provenance()?;
        let (bytes, image_stat) = loaded_bytes(Path::new("/proc/self/exe")).map_err(|err| {
            if err == Error::Missing {
                Error::WrongImage
            } else {
                err
            }
        })?;
        verify_static_elf(&bytes, target)?;
        verify_post_link(&bytes, text(&provenance, "build_profile")?)?;
        let image_sha = hash(&bytes);
        let logical_name = format!("onlyalpha_backend-{VERSION}-{target}.elf");
        let resource =
            ImplementationArtifact::new(&logical_name, &image_sha).map_err(|_| Error::Corrupt)?;
        // ADR 0112 gives one content to each provider version. Every native
        // implementation binds these ELF bytes, even across equivalent builds.
        let provider_version = format!("{SEMANTIC_VERSION}+elf.{image_sha}");
        let provider =
            native_operators::provider_record(&resource, &provider_version, DISTRIBUTION, VERSION)
                .map_err(|_| Error::Corrupt)?;
        let full_implementations =
            native_operators::implementation_manifests(&resource).map_err(|_| Error::Corrupt)?;
        let implementations = implementation_summaries(&full_implementations)?;
        let assets = provider_assets(&provider)?;
        let core = json!({
            "schema_version": 1, "distribution_name": DISTRIBUTION,
            "distribution_version": VERSION, "artifact_sha256": image_sha
        });
        let tested_core = digest(&core)?;
        let installed_probe = installed_probe(&image_sha)?;
        let capabilities = capabilities_for_probe(&installed_probe, ProbeSource::Current)?;
        let build_handoff = json!({
            "schema_version": super::build_evidence::VERSION,
            "contract": super::build_evidence::CONTRACT,
            "source": provenance,
            "image": {
                "artifact_sha256": image_sha, "artifact_size": bytes.len(),
                "target": target, "version": VERSION
            }
        });
        let catalog = signed(
            json!({
                "schema_version": 1,
                "contract": "ONLYALPHA_NATIVE_RUST_RESEARCH_CATALOG_V1",
                "providers": [provider],
                "implementations": full_implementations,
                "native_build": provenance,
                "build_handoff_fingerprint": digest(&build_handoff)?,
                "target": target,
                "core_execution_fingerprint": tested_core,
                "numeric_policy": NUMERIC_POLICY,
                "operator_semantic_version": SEMANTIC_VERSION,
                "installed_probe": installed_probe
            }),
            "catalog_generation_fingerprint",
        )?;
        let provider = &catalog["providers"][0];
        let closure = signed(
            json!({
                "schema_version": 1, "contract": "ONLYALPHA_NATIVE_RUST_TESTED_CORE_V1",
                "source": provenance,
                "target": target,
                "artifact_sha256": image_sha,
                "core_execution_fingerprint": tested_core,
                "catalog_generation_fingerprint": catalog["catalog_generation_fingerprint"],
                "numeric_policy": NUMERIC_POLICY,
                "operator_semantic_version": SEMANTIC_VERSION,
                "probe": installed_probe
            }),
            "closure_fingerprint",
        )?;
        let artifact = signed(
            json!({
                "schema_version": 2, "role": "BACKEND_RUNTIME",
                "source_provenance_authority": "ONLYALPHA_GIT",
                "source_repository": closure["source"]["repository"],
                "source_revision": closure["source"]["revision"],
                "distribution_name": DISTRIBUTION, "distribution_version": VERSION,
                "artifact_logical_name": logical_name,
                "artifact_sha256": image_sha, "artifact_size": bytes.len(),
                "tested_core_execution_fingerprint": tested_core,
                "provider_id": provider["manifest"]["provider_id"],
                "provider_version": provider["manifest"]["provider_version"],
                "provider_content_fingerprint": provider["content_fingerprint"],
                "assets": assets, "implementations": implementations,
                "execution_capabilities": capabilities
            }),
            "manifest_fingerprint",
        )?;
        let manifest = signed(
            json!({
                "schema_version": 1, "core_execution": core,
                "artifact_manifest_fingerprints": [artifact["manifest_fingerprint"]],
                "artifact_sha256s": [image_sha],
                "providers": [{
                    "provider_id": artifact["provider_id"],
                    "provider_version": artifact["provider_version"],
                    "provider_content_fingerprint": artifact["provider_content_fingerprint"],
                    "artifact_sha256": image_sha
                }],
                "catalog_generation_fingerprint": catalog["catalog_generation_fingerprint"],
                "implementations": implementations, "private_factor_bindings": []
            }),
            "runtime_generation_fingerprint",
        )?;
        let validation = signed(
            json!({
                "schema_version": 1,
                "validation_contract_version": "ONLYALPHA_RUNTIME_GENERATION_VALIDATION@1",
                "runtime_generation_fingerprint": manifest["runtime_generation_fingerprint"],
                "core_execution_fingerprint": tested_core,
                "artifact_manifest_fingerprints": manifest["artifact_manifest_fingerprints"],
                "artifact_sha256s": manifest["artifact_sha256s"],
                "providers": manifest["providers"],
                "catalog_generation_fingerprint": manifest["catalog_generation_fingerprint"],
                "implementations": manifest["implementations"],
                "private_factor_bindings": manifest["private_factor_bindings"]
            }),
            "validation_evidence_fingerprint",
        )?;
        let installed = signed(
            json!({
                "schema_version": 1,
                "contract": "ONLYALPHA_INSTALLED_NATIVE_RUST_RESEARCH_ENVIRONMENT_V1",
                "loaded_image": {
                    "artifact_sha256": image_sha,
                    "artifact_size": bytes.len(),
                    "target": target,
                    "version": VERSION,
                    "execution_capabilities": artifact["execution_capabilities"]
                },
                "artifact_manifest_fingerprint": artifact["manifest_fingerprint"],
                "runtime_generation_fingerprint": manifest["runtime_generation_fingerprint"],
                "validation_evidence_fingerprint": validation["validation_evidence_fingerprint"],
                "build_handoff": build_handoff,
                "tested_core": closure,
                "catalog": catalog
            }),
            "installed_proof_fingerprint",
        )?;
        Ok(Self {
            bytes,
            image_stat,
            artifact,
            manifest,
            validation,
            installed,
            build_handoff,
        })
    }

    /// A native Generation has exactly one BACKEND_RUNTIME. Calculation
    /// registrations and a preparation release cannot satisfy an execution pair.
    pub(super) fn require_execution(&self, kind: RunCommandKind) -> Result<()> {
        self.require_artifact()?;
        if !execution_advertised(kind, &self.installed)? {
            return Err(Error::Missing);
        }
        Ok(())
    }

    pub(super) fn require_backtest_execution(&self, profile: &str) -> Result<()> {
        self.require_artifact()?;
        if !backtest_execution_advertised(profile, &self.installed)? {
            return Err(Error::Missing);
        }
        Ok(())
    }

    fn require_artifact(&self) -> Result<()> {
        if self.manifest["artifact_sha256s"] != json!([self.artifact["artifact_sha256"]])
            || self.manifest["artifact_manifest_fingerprints"]
                != json!([self.artifact["manifest_fingerprint"]])
            || self.artifact["role"] != "BACKEND_RUNTIME"
            || self.artifact["schema_version"] != 2
            || self.artifact["execution_capabilities"]
                != self.installed["loaded_image"]["execution_capabilities"]
        {
            return Err(Error::Corrupt);
        }
        Ok(())
    }
}

fn execution_capability(contract: &str) -> Value {
    let kind = if contract == TIME_SERIES {
        "RESEARCH"
    } else {
        "BACKTEST"
    };
    json!({"kind":kind,"contract":contract})
}

fn installed_probe(image_sha: &str) -> Result<Value> {
    let input = probe()?;
    let mut executions = Vec::new();
    for contract in JOBS {
        let evidence = match contract {
            TIME_SERIES => crate::worker::execution_probe(RunCommandKind::Research, image_sha)?,
            FINITE_SPOT => crate::worker::execution_probe(RunCommandKind::Backtest, image_sha)?,
            _ => minute::probe::run(Profile::from_contract(contract)?, image_sha)?,
        };
        executions.push(json!({"capability":execution_capability(contract), "evidence":evidence}));
    }
    Ok(json!({
        "contract": EXECUTION_PROBE, "input_admission": input, "executions": executions
    }))
}

/// Historical reads use the original test evidence, never the adapters or test
/// results of the observing process. The 3.2 input-only record stays unchanged.
fn capabilities_for_probe(probe: &Value, source: ProbeSource) -> Result<Value> {
    let input = json!({
        "contract":"ONLYALPHA_NATIVE_RUST_RESEARCH_PROBE_V1",
        "expression":"Mean($close, 3)", "input":["2","6","10","14"],
        "values":[null,null,"6","10"]
    });
    let mut capabilities = vec![json!({"kind":"RESEARCH", "contract":INPUT})];
    if *probe == input {
        return Ok(Value::Array(capabilities));
    }
    exact_fields(probe, &["contract", "input_admission", "executions"])?;
    let executions = probe["executions"].as_array().ok_or(Error::Corrupt)?;
    if probe["contract"] != EXECUTION_PROBE
        || probe["input_admission"] != input
        || executions.is_empty()
        || executions.len() > JOBS.len()
    {
        return Err(Error::Corrupt);
    }
    // 同一 kind 可有多个独立契约。重复、错序以及借用另一契约的探针均拒绝。
    let mut allowed = JOBS.into_iter();
    let mut market = match source {
        ProbeSource::Current => Some(MarketProbe::CURRENT),
        ProbeSource::Retained => None,
    };
    for execution in executions {
        exact_fields(execution, &["capability", "evidence"])?;
        let pair = &execution["capability"];
        let contract = text(pair, "contract")?;
        if !allowed.any(|next| next == contract) || *pair != execution_capability(contract) {
            return Err(Error::Corrupt);
        }
        let evidence = &execution["evidence"];
        // 同代际所有回测探针必须使用同一个组件。研究探针无需市场工件。
        if market.is_none() && pair["kind"] == "BACKTEST" {
            let sha256 = text(evidence, "artifact_sha256")?;
            let size = evidence["artifact_size"].as_u64().ok_or(Error::Corrupt)?;
            if !super::is_digest(sha256) || size == 0 {
                return Err(Error::Corrupt);
            }
            market = Some(MarketProbe { size, sha256 });
        }
        verify_execution_probe(pair, evidence, market)?;
        capabilities.push(pair.clone());
    }
    Ok(Value::Array(capabilities))
}

fn verify_execution_probe(
    pair: &Value,
    evidence: &Value,
    market: Option<MarketProbe<'_>>,
) -> Result<()> {
    exact_fields(pair, &["kind", "contract"])?;
    let contract = text(pair, "contract")?;
    let content = text(evidence, "content_sha256")?;
    let expected = match (text(pair, "kind")?, contract, market) {
        ("RESEARCH", TIME_SERIES, _) => json!({
            "contract":"ONLYALPHA_TIME_SERIES_EXECUTION_PROBE_V1",
            "complete_pairs":[4,4], "altered_body_rejected":true,
            "altered_binding_rejected":true, "content_sha256":content,
        }),
        ("BACKTEST", FINITE_SPOT, Some(market)) => json!({
            "contract":"ONLYALPHA_SPOT_EXECUTION_PROBE_V2",
            "execution_config_version":5, "account_checkpoint_version":6, "final_quantity":"0",
            "bars":6, "trades":2, "fill_sequences":[4,6],
            "fees":"0.00200000", "final_cash":"9999.99760000",
            "artifact_size":market.size, "artifact_sha256":market.sha256,
            "altered_body_rejected":true, "altered_binding_rejected":true,
            "content_sha256":content,
        }),
        ("BACKTEST", minute::SPOT_CONTRACT | minute::USDM_CONTRACT, Some(market)) => {
            return minute::probe::verify_bound(
                Profile::from_contract(contract)?,
                evidence,
                market,
            );
        }
        _ => return Err(Error::Corrupt),
    };
    if !super::is_digest(content) || *evidence != expected {
        return Err(Error::Corrupt);
    }
    Ok(())
}

fn implementation_summaries(implementations: &[Value]) -> Result<Vec<Value>> {
    let mut ordered = BTreeMap::new();
    for implementation in implementations {
        let reference = &implementation["calculation_type_reference"];
        let key = (
            text(reference, "kind")?,
            text(reference, "type_id")?,
            text(reference, "semantic_version")?,
            text(implementation, "backend_kind")?,
            text(implementation, "implementation_fingerprint")?,
        );
        if ordered
            .insert(
                key,
                json!({
                    "kind": key.0, "type_id": key.1, "semantic_version": key.2,
                    "backend": key.3, "implementation_fingerprint": key.4
                }),
            )
            .is_some()
        {
            return Err(Error::Corrupt);
        }
    }
    if ordered.is_empty() {
        return Err(Error::Corrupt);
    }
    Ok(ordered.into_values().collect())
}

fn provider_assets(provider: &Value) -> Result<Vec<Value>> {
    let mut ordered = BTreeMap::new();
    for calculation in provider["calculations"].as_array().ok_or(Error::Corrupt)? {
        let reference = &calculation["type"];
        let key = (
            text(reference, "kind")?,
            text(reference, "type_id")?,
            text(reference, "semantic_version")?,
        );
        let summary = json!({
            "kind": key.0, "asset_id": key.1, "semantic_version": key.2,
            "content_fingerprint": digest(reference)?
        });
        if ordered
            .insert(key, summary.clone())
            .is_some_and(|previous| previous != summary)
        {
            return Err(Error::Corrupt);
        }
    }
    Ok(ordered.into_values().collect())
}

fn provenance() -> Result<Value> {
    let repository =
        option_env!("ONLYALPHA_NATIVE_BUILD_REPOSITORY").ok_or(Error::UnprovenBuild)?;
    let revision = option_env!("ONLYALPHA_NATIVE_BUILD_REVISION").ok_or(Error::UnprovenBuild)?;
    let source = option_env!("ONLYALPHA_NATIVE_BUILD_SOURCE_SHA256").ok_or(Error::UnprovenBuild)?;
    let closure =
        option_env!("ONLYALPHA_NATIVE_BUILD_CLOSURE_SHA256").ok_or(Error::UnprovenBuild)?;
    let lock = option_env!("ONLYALPHA_NATIVE_BUILD_LOCK_SHA256").ok_or(Error::UnprovenBuild)?;
    let toolchain = option_env!("ONLYALPHA_NATIVE_BUILD_TOOLCHAIN").ok_or(Error::UnprovenBuild)?;
    let profile = option_env!("ONLYALPHA_NATIVE_BUILD_PROFILE").ok_or(Error::UnprovenBuild)?;
    if !identity(repository)
        || !identity(toolchain)
        || !identity(profile)
        || profile != super::diagnostic::profile(profile.ends_with("-strip-symbols"))?
        || !matches!(revision.len(), 40 | 64)
        || !super::lower_hex(revision)
        || [source, closure, lock]
            .iter()
            .any(|value| !super::is_digest(value))
        || lock != hash(include_bytes!("../../Cargo.lock"))
    {
        return Err(Error::UnprovenBuild);
    }
    Ok(json!({
        "repository": repository, "revision": revision, "source_sha256": source,
        "closure_sha256": closure, "cargo_lock_sha256": lock, "toolchain": toolchain,
        "build_profile": profile
    }))
}

fn probe() -> Result<Value> {
    let formula = "Mean($close, 3)";
    let expression = FactorExpr::compile(formula).map_err(|_| Error::Corrupt)?;
    let input = ["2", "6", "10", "14"];
    let values = input
        .iter()
        .map(|value| {
            value
                .parse::<Decimal>()
                .map(Some)
                .map_err(|_| Error::Corrupt)
        })
        .collect::<Result<Vec<_>>>()?;
    let axis = [1, 2, 3, 4].map(|at| OnlyTimestamp::from_unix_nanos(at.into()));
    let instrument: OnlyInstrumentId = "PROBE.ONLYALPHA".parse().map_err(|_| Error::Corrupt)?;
    let snapshot = digest(&json!(["ONLYALPHA_RUNTIME_PROBE_INPUT_V1", input]))?;
    let panel = ResearchPanel::new(
        &snapshot,
        vec![(
            instrument,
            axis.to_vec(),
            BTreeMap::from([("close".into(), values)]),
        )],
        2,
    )
    .map_err(|_| Error::Corrupt)?;
    let target = TargetExpr::compile("$close").map_err(|_| Error::Corrupt)?;
    let plan = ResearchPlan::new(
        vec![("mean".into(), expression)],
        vec![("same-close".into(), target)],
        2,
    )
    .map_err(|_| Error::Corrupt)?;
    let result = OnlyAlphaRuntime::new()
        .and_then(|runtime| runtime.run_research(&panel, &plan))
        .map_err(|_| Error::Corrupt)?;
    let [output] = result.factors() else {
        return Err(Error::Corrupt);
    };
    let [row] = output.values.as_slice() else {
        return Err(Error::Corrupt);
    };
    let values = row
        .iter()
        .map(|cell| {
            cell.as_ref()
                .map(|value| value.normalized().to_plain_string())
        })
        .collect::<Vec<_>>();
    Ok(
        json!({"contract": "ONLYALPHA_NATIVE_RUST_RESEARCH_PROBE_V1",
        "expression": formula, "input": input, "values": values}),
    )
}

pub(super) fn verify_process(pid: u32, descriptor: &Value) -> Result<()> {
    let (bytes, _) = loaded_bytes(Path::new(&format!("/proc/{pid}/exe")))?;
    let expected = &descriptor["loaded_image"];
    if expected["artifact_size"] != bytes.len()
        || hash(&bytes) != text(expected, "artifact_sha256")?
    {
        return Err(Error::WrongImage);
    }
    Ok(())
}

fn loaded_bytes(path: &Path) -> Result<(Vec<u8>, rustix::fs::Stat)> {
    use rustix::fs::{FileType, fstat};

    // The process can exit between its descriptor and either observation.
    // A missing procfs entry is not a positive image mismatch.
    let open_image = || {
        File::open(path).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => Error::Missing,
            _ => Error::Unavailable,
        })
    };
    let executable = open_image()?;
    let before = fstat(&executable)?;
    let length = usize::try_from(before.st_size).map_err(|_| Error::WrongImage)?;
    if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile || length == 0 {
        return Err(Error::WrongImage);
    }
    if length > MAX_ELF_BYTES {
        return Err(Error::Limit);
    }
    let mut bytes = Vec::with_capacity(length);
    (&executable)
        .take(MAX_ELF_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let after = fstat(&executable)?;
    let selected = fstat(open_image()?)?;
    if !super::storage::same_stat(&before, &after)
        || !super::storage::same_stat(&before, &selected)
        || length != bytes.len()
    {
        return Err(Error::WrongImage);
    }
    Ok((bytes, before))
}

fn number<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N]> {
    bytes
        .get(offset..offset.checked_add(N).ok_or(Error::WrongImage)?)
        .and_then(|value| value.try_into().ok())
        .ok_or(Error::WrongImage)
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(number(bytes, at)?))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(number(bytes, at)?))
}

fn usize_at(bytes: &[u8], at: usize) -> Result<usize> {
    u64::from_le_bytes(number(bytes, at)?)
        .try_into()
        .map_err(|_| Error::WrongImage)
}

pub(super) fn verify_static_elf(bytes: &[u8], target: &str) -> Result<()> {
    if bytes.get(..7) != Some(b"\x7fELF\x02\x01\x01")
        || !matches!(u16_at(bytes, 16)?, 2 | 3)
        || u16_at(bytes, 18)? != super::build_evidence::elf_machine(target)?
        || u32_at(bytes, 20)? != 1
        || u16_at(bytes, 52)? != 64
        || u16_at(bytes, 54)? != 56
    {
        return Err(Error::WrongImage);
    }
    let start = usize_at(bytes, 32)?;
    let count = usize::from(u16_at(bytes, 56)?);
    let end = start.checked_add(count * 56).ok_or(Error::WrongImage)?;
    if start < 64 || count == 0 || end > bytes.len() {
        return Err(Error::WrongImage);
    }
    let mut loadable = false;
    for row in bytes[start..end].as_chunks::<56>().0 {
        match u32_at(row, 0)? {
            1 => loadable = true,
            3 => return Err(Error::WrongImage), // PT_INTERP needs an external loader.
            2 => {
                let offset = usize_at(row, 8)?;
                let size = usize_at(row, 32)?;
                let finish = offset.checked_add(size).ok_or(Error::WrongImage)?;
                let section = bytes.get(offset..finish).ok_or(Error::WrongImage)?;
                if size == 0 || size % 16 != 0 {
                    return Err(Error::WrongImage);
                }
                let mut terminated = false;
                for entry in section.as_chunks::<16>().0 {
                    match u64::from_le_bytes(number(entry, 0)?) {
                        0 => {
                            terminated = true;
                            break;
                        }
                        1 | 0x7fff_fffd | 0x7fff_ffff => return Err(Error::WrongImage),
                        _ => {} // A static PIE may keep relocation metadata.
                    }
                }
                if !terminated {
                    return Err(Error::WrongImage);
                }
            }
            _ => {}
        }
    }
    if !loadable {
        return Err(Error::WrongImage);
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn static_elf_binds_target_machine_and_rejects_external_loaders() {
    let arm = "aarch64-unknown-linux-musl";
    let x86 = "x86_64-unknown-linux-musl";
    for (target, other, machine) in [(arm, x86, 183_u16), (x86, arm, 62_u16)] {
        let mut elf = [0_u8; 208];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16] = 3; // ET_DYN，静态 PIE
        elf[18..20].copy_from_slice(&machine.to_le_bytes());
        elf[20] = 1;
        elf[32] = 64;
        elf[52] = 64;
        elf[54] = 56;
        elf[56] = 2;
        elf[64] = 1; // PT_LOAD
        elf[120] = 2; // PT_DYNAMIC，只有 DT_NULL
        elf[128] = 176;
        elf[152] = 32;
        assert_eq!(verify_static_elf(&elf, target), Ok(()));
        for wrong in [other, "x86_64-unknown-linux-gnu", "unknown"] {
            assert_eq!(verify_static_elf(&elf, wrong), Err(Error::WrongImage));
        }
        elf[176] = 1; // DT_NEEDED
        assert_eq!(verify_static_elf(&elf, target), Err(Error::WrongImage));
        elf[176] = 0;
        elf[120] = 3; // PT_INTERP
        assert_eq!(verify_static_elf(&elf, target), Err(Error::WrongImage));
    }
}

/// Check the V2 post-link claim against the actual ELF64 section table. A
/// dynamic symbol table used for relocations cannot stand in for .symtab.
pub(super) fn verify_post_link(bytes: &[u8], profile: &str) -> Result<()> {
    const SECTION_SIZE: usize = 64;
    const SYMBOL_SIZE: usize = 24;
    const SHT_SYMTAB: u32 = 2;
    const SHT_STRTAB: u32 = 3;
    let offset = usize_at(bytes, 40)?;
    let count = usize::from(u16_at(bytes, 60)?);
    let names = usize::from(u16_at(bytes, 62)?);
    if offset < SECTION_SIZE
        || usize::from(u16_at(bytes, 58)?) != SECTION_SIZE
        || count == 0
        || names == 0
        || names >= count
    {
        return Err(Error::WrongImage);
    }
    let (table, _) = bytes
        .get(offset..)
        .and_then(|b| b.get(..count * SECTION_SIZE))
        .ok_or(Error::WrongImage)?
        .as_chunks::<SECTION_SIZE>();
    let section = |index: usize| table.get(index).ok_or(Error::WrongImage);
    let contents = |header: &[u8]| {
        let start = usize_at(header, 24)?;
        let size = usize_at(header, 32)?;
        bytes
            .get(start..)
            .and_then(|b| b.get(..size))
            .ok_or(Error::WrongImage)
    };
    let strings = |index| {
        let header = section(index)?;
        let data = contents(header)?;
        if u32_at(header, 4)? != SHT_STRTAB || data.first() != Some(&0) || data.last() != Some(&0) {
            return Err(Error::WrongImage);
        }
        Ok(data)
    };
    let names_table = strings(names)?;
    let mut present = false;
    for header in table {
        let name = names_table
            .get(u32_at(header, 0)? as usize..)
            .ok_or(Error::WrongImage)?;
        let regular = u32_at(header, 4)? == SHT_SYMTAB;
        if regular != name.starts_with(b".symtab\0") {
            return Err(Error::WrongImage);
        }
        if !regular {
            continue;
        }
        let linked = u32_at(header, 40)? as usize;
        let symbols = contents(header)?;
        if present
            || linked == names
            || usize_at(header, 56)? != SYMBOL_SIZE
            || symbols.len() < 2 * SYMBOL_SIZE
            || symbols.len() % SYMBOL_SIZE != 0
            || symbols[..SYMBOL_SIZE] != [0; SYMBOL_SIZE]
        {
            return Err(Error::WrongImage);
        }
        let strings = strings(linked)?;
        let mut named = false;
        for symbol in symbols.as_chunks::<SYMBOL_SIZE>().0 {
            let name = *strings
                .get(u32_at(symbol, 0)? as usize)
                .ok_or(Error::WrongImage)?;
            named |= name != 0;
        }
        if !named {
            return Err(Error::WrongImage);
        }
        present = true;
    }
    if !profile.ends_with(if present {
        "-strip-none"
    } else {
        "-strip-symbols"
    }) {
        return Err(Error::WrongImage);
    }
    Ok(())
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    fn probes(size: u64, sha: &str) -> Value {
        let content = hash(b"controlled economic result");
        json!({
            "contract":EXECUTION_PROBE, "input_admission":probe().unwrap(),
            "executions":[
                {"capability":execution_capability(FINITE_SPOT), "evidence":{
                    "contract":"ONLYALPHA_SPOT_EXECUTION_PROBE_V2",
                    "execution_config_version":5, "account_checkpoint_version":6,
                    "final_quantity":"0", "bars":6, "trades":2, "fill_sequences":[4,6],
                    "fees":"0.00200000", "final_cash":"9999.99760000",
                    "artifact_size":size, "artifact_sha256":sha,
                    "altered_body_rejected":true, "altered_binding_rejected":true,
                    "content_sha256":content
                }},
                {"capability":execution_capability(minute::SPOT_CONTRACT), "evidence":{
                    "contract":"ONLYALPHA_MINUTE_SPOT_EXECUTION_PROBE_V1",
                    "profile":Profile::Spot.name(), "market":Profile::Spot.market(),
                    "strategy_entries":["official_minute_spot_round_trip","moving_average_strategy","weighted_spot_strategy","threshold_spot_strategy","dual_spot_strategy","conditional_spot_strategy"],
                    "execution_config_version":4, "account_checkpoint_version":5,
                    "bars":12, "trades":2, "fill_sequences":[2,12], "fees":"0.00000000",
                    "funding":"NOT_APPLICABLE", "final_cash":"1000.02000000",
                    "artifact_size":size, "artifact_sha256":sha,
                    "altered_body_rejected":true, "altered_binding_rejected":true,
                    "content_sha256":content, "execution_market_sha256":hash(b"market"),
                    "model_sha256":hash(b"model"), "rule_binding_sha256":hash(b"binding")
                }}
            ]
        })
    }

    fn seal(probe: &Value) -> (Value, String) {
        let catalog = signed(
            json!({"installed_probe":probe}),
            "catalog_generation_fingerprint",
        )
        .unwrap();
        let id = text(&catalog, "catalog_generation_fingerprint")
            .unwrap()
            .to_owned();
        let tested = signed(
            json!({"probe":probe, "catalog_generation_fingerprint":id}),
            "closure_fingerprint",
        )
        .unwrap();
        let descriptor = json!({
            "catalog":catalog, "tested_core":tested,
            "loaded_image":{"execution_capabilities":[
                {"kind":"RESEARCH","contract":INPUT},execution_capability(FINITE_SPOT),
                execution_capability(minute::SPOT_CONTRACT)
            ]}
        });
        (descriptor, id)
    }

    #[test]
    fn retained_market_identity_never_authorizes_new_work() {
        let (old, id) = seal(&probes(678, &hash(b"previous market")));
        assert!(retained_declarations(&old, &id).is_ok());
        let current = seal(&probes(PROBE_SIZE as u64, PROBE_SHA256)).0;
        assert_eq!(retained_declarations(&current, &id), Err(Error::Corrupt));
        assert!(verified_backtest_probe(Profile::Usdm.name(), &old).is_err());
        for profile in [super::super::BACKTEST_PROFILE, Profile::Spot.name()] {
            let retained = verified_backtest_probe(profile, &old).unwrap();
            assert_eq!(retained["artifact_sha256"], hash(b"previous market"));
            assert_eq!(retained["artifact_size"], 678);
            assert_eq!(
                backtest_execution_advertised(profile, &old),
                Err(Error::Corrupt)
            );
            assert_eq!(backtest_execution_advertised(profile, &current), Ok(true));
        }
        let mut altered = old.clone();
        altered["tested_core"]["closure_fingerprint"] = json!(hash(b"wrong closure"));
        assert_eq!(retained_declarations(&altered, &id), Err(Error::Corrupt));
        let mut altered = old;
        altered["catalog"]["installed_probe"]["executions"][0]["evidence"]["artifact_size"] =
            json!(679);
        assert_eq!(retained_declarations(&altered, &id), Err(Error::Corrupt));
    }

    #[test]
    fn retained_market_rejects_mixed_artifacts_and_altered_economics() {
        let original = probes(678, &hash(b"previous market"));
        for (index, field, value) in [
            (0, "artifact_size", json!(0)),
            (0, "artifact_sha256", json!("invalid")),
            (1, "artifact_size", json!(679)),
            (1, "artifact_sha256", json!(PROBE_SHA256)),
            (1, "final_cash", json!("0")),
            (0, "altered_binding_rejected", json!(false)),
        ] {
            let mut changed = original.clone();
            changed["executions"][index]["evidence"][field] = value;
            let (descriptor, id) = seal(&changed);
            assert_eq!(retained_declarations(&descriptor, &id), Err(Error::Corrupt));
        }
    }
}
