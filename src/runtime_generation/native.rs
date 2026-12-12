//! Evidence from the ELF actually executing this Backend process.

use std::{collections::BTreeMap, fs::File, io::Read};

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

use super::{Error, Result, digest, hash, identity, signed, text};

pub(super) const MAX_ELF_BYTES: usize = 256 * 1024 * 1024;
pub(super) const CONTRACT: &str = "onlyalpha.research.input-admission/1";
const DISTRIBUTION: &str = "onlyalpha-backend";
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Inspect the native Backend image and the closed Research input capability it provides.
pub fn describe_native_runtime() -> Result<Value> {
    Ok(LoadedRuntime::capture()?.installed)
}

pub(super) struct LoadedRuntime {
    pub(super) bytes: Vec<u8>,
    pub(super) artifact: Value,
    pub(super) manifest: Value,
    pub(super) validation: Value,
    pub(super) installed: Value,
    pub(super) build_handoff: Value,
}

impl LoadedRuntime {
    pub(super) fn capture() -> Result<Self> {
        let target = target()?;
        let provenance = provenance()?;
        let bytes = loaded_bytes()?;
        verify_arm64_static_elf(&bytes)?;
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
        let installed_probe = probe()?;
        let build_handoff = json!({
            "schema_version": 2,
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
                "execution_capabilities": [{"kind": "RESEARCH", "contract": CONTRACT}]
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
            artifact,
            manifest,
            validation,
            installed,
            build_handoff,
        })
    }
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
    let values = json!(values);
    if values != json!([null, null, "6", "10"]) {
        return Err(Error::Corrupt);
    }
    Ok(
        json!({"contract": "ONLYALPHA_NATIVE_RUST_RESEARCH_PROBE_V1",
        "expression": formula, "input": input, "values": values}),
    )
}

fn target() -> Result<&'static str> {
    if cfg!(all(
        target_os = "linux",
        target_arch = "aarch64",
        target_env = "musl"
    )) {
        Ok("aarch64-unknown-linux-musl")
    } else if cfg!(all(
        target_os = "linux",
        target_arch = "aarch64",
        target_env = "gnu"
    )) {
        Ok("aarch64-unknown-linux-gnu")
    } else {
        Err(Error::WrongImage)
    }
}

fn loaded_bytes() -> Result<Vec<u8>> {
    use rustix::fs::{FileType, fstat};

    let executable = File::open("/proc/self/exe").map_err(|_| Error::WrongImage)?;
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
    let selected = fstat(File::open("/proc/self/exe").map_err(|_| Error::WrongImage)?)?;
    if !super::storage::same_stat(&before, &after)
        || !super::storage::same_stat(&before, &selected)
        || length != bytes.len()
    {
        return Err(Error::WrongImage);
    }
    Ok(bytes)
}

pub(super) fn verify_arm64_static_elf(bytes: &[u8]) -> Result<()> {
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
    if bytes.get(..7) != Some(b"\x7fELF\x02\x01\x01")
        || !matches!(u16_at(bytes, 16)?, 2 | 3)
        || u16_at(bytes, 18)? != 183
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
    for row in bytes[start..end].chunks_exact(56) {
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
                for entry in section.chunks_exact(16) {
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
