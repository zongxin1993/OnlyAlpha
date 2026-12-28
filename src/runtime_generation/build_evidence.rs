//! Independently recomputable release inputs for the retained native image.

use std::path::Path;

mod manifest;
use manifest::{Format, parse_fields};

use onlyalpha_json::{Value, parse_record};

use super::{
    Error, LIMIT, Result, digest, exact_fields, hash, is_digest, parse_line,
    storage::{Access, Directory, PinnedFile},
    text,
};

pub(super) const ELF_HANDOFF: &str = manifest::ELF_HANDOFF;
pub(super) const CONTRACT: &str = if cfg!(target_os = "macos") {
    manifest::MAC_HANDOFF
} else {
    ELF_HANDOFF
};
pub(super) const VERSION: u64 = if cfg!(target_os = "macos") {
    manifest::MAC_VERSION
} else {
    2
};

/// 新工作必须匹配当前程序的编译目标。历史原件另按原目标复核。
fn native_builder() -> Result<manifest::LinuxBuilder> {
    match (
        cfg!(all(target_os = "linux", target_env = "musl")),
        std::env::consts::ARCH,
    ) {
        (true, "aarch64") => Ok(manifest::ARM64),
        (true, "x86_64") => Ok(manifest::AMD64),
        _ => Err(Error::WrongImage),
    }
}

pub(super) fn native_target() -> Result<&'static str> {
    Ok(native_builder()?.target)
}

pub(super) fn elf_machine(target: &str) -> Result<u16> {
    manifest::archived_builder(target)
        .map(|builder| builder.machine)
        .map_err(|_| Error::WrongImage)
}
// 只能由独立核实并经负责人另批的工具基线提供。缺证时不接纳任何候选。
const APPROVED_BUILDER: Option<manifest::ApprovedBuilder<'static>> = None;
const SLOTS: &[&str] = if super::diagnostic::DEVELOPMENT_STORE.is_some() {
    &["A"]
} else {
    &["A", "B"]
};
const FIELD_COUNT: usize = FIELDS.len()
    + 1
    + super::diagnostic::ENABLED as usize
    + super::diagnostic::DEVELOPMENT_STORE.is_some() as usize;

const APPROVED: &str = "/run/onlyalpha-approved";
const SOURCE: &str = "source-snapshot.json";
const LOCK: &str = "cargo-lock.txt";
const GRAPH: &str = "cargo-closure.txt";
const COMPILER: &str = "rustc-version.txt";
const CLOSURE: &str = "build-closure.txt";
const FIELDS: &[&str] = &[
    "repository",
    "source_snapshot",
    "source_revision",
    "cargo_lock",
    "cargo_target_graph",
    "rustc_metadata",
    "target",
    "toolchain",
    "cargo_arguments",
    "post_link",
];

pub(super) struct BuildEvidence {
    approval: Vec<PinnedFile>,
    builder: Option<Vec<u8>>,
    snapshot: Vec<u8>,
    lock: Vec<u8>,
    graph: Vec<u8>,
    compiler: Vec<u8>,
    closure: Vec<u8>,
}

impl BuildEvidence {
    pub(super) fn load_release(path: &Path, expected: &Value) -> Result<Self> {
        let parent = path.parent().ok_or(Error::UnprovenBuild)?;
        let stem = path
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or(Error::UnprovenBuild)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Error::UnprovenBuild)?;
        let directory = Directory::open(parent)?;
        let handoff = directory.read(name, Access::Record, LIMIT)?;
        if parse_line(&handoff)? != *expected {
            return Err(Error::UnprovenBuild);
        }
        let mut witness = Self::read(&directory, &format!("{stem}.closure"), Format::HOST)?;
        witness.approval = witness.verify_current(expected)?;
        Ok(witness)
    }

    pub(super) fn verify_approval(&self) -> Result<()> {
        self.approval.iter().try_for_each(PinnedFile::verify)
    }

    pub(super) fn verify_retained(
        directory: &Directory,
        handoff: &Value,
    ) -> Result<Vec<PinnedFile>> {
        Self::read(directory, CLOSURE, Format::HOST)?.verify_current(handoff)
    }

    fn verify_current(&self, handoff: &Value) -> Result<Vec<PinnedFile>> {
        self.verify(handoff, Format::HOST)?;
        let (pins, approved) = Self::approval(handoff, Some(&self.closure))?;
        let fields = parse_fields(&self.closure, "=")?;
        manifest::current_elf(
            fields["target"],
            fields["image"],
            &self.compiler,
            &self.closure,
            Some(&hash(&approved)),
        )?;
        Ok(pins)
    }

    /// 选取实际加载映像的批准原件。签发入口没有候选目录，仅接受程序内绑定的闭包。
    pub(super) fn approval(
        handoff: &Value,
        candidate: Option<&[u8]>,
    ) -> Result<(Vec<PinnedFile>, Vec<u8>)> {
        let builder = native_builder()?;
        if handoff["image"]["target"] != builder.target {
            return Err(Error::UnprovenBuild);
        }
        let directory = Directory::open(Path::new(APPROVED))?;
        let loaded = super::canonical_line(handoff)?;
        manifest::approval_inventory(&directory.deployed_names()?)?;
        let mut pins = Vec::new();
        let mut first: Option<Vec<u8>> = None;
        let mut approved = None;
        for &slot in SLOTS {
            let name = format!("handoff-{slot}.json");
            let closure = format!("handoff-{slot}.closure");
            let (original, identity) = directory.deployed_record(&name, LIMIT)?;
            let (raw, proof) = directory.deployed_record(&closure, LIMIT)?;
            let record = parse_line(&original)?;
            let source = &record["source"];
            let fields = parse_fields(&raw, "=")?;
            super::diagnostic::verify_scope(fields.get("diagnostic_scope").copied())?;
            if record["contract"] != ELF_HANDOFF
                || record["schema_version"] != 2
                || record["image"]["target"] != builder.target
                || record["image"]["version"] != handoff["image"]["version"]
                || !is_digest(text(&record["image"], "artifact_sha256")?)
                || record["image"]["artifact_size"].as_u64().unwrap_or(0) == 0
                || fields.len() != FIELD_COUNT
                || fields.get("development_store").copied() != super::diagnostic::DEVELOPMENT_STORE
                || !FIELDS.iter().all(|key| fields.contains_key(key))
                || fields.get("image") != Some(&builder.image)
                || fields["rustc_metadata"] != builder.compiler
                || fields["target"] != builder.target
                || fields["repository"] != source["repository"]
                || fields["source_snapshot"] != source["source_sha256"]
                || fields["source_revision"] != source["revision"]
                || fields["cargo_lock"] != source["cargo_lock_sha256"]
                || fields["toolchain"] != source["toolchain"]
                || hash(&raw) != source["closure_sha256"]
                || source["build_profile"] != super::diagnostic::profile(slot == "B")?
            {
                return Err(Error::UnprovenBuild);
            }
            if original == loaded {
                manifest::approved_pair(slot, &loaded, candidate, &original, &raw)?;
                if approved.replace(raw.clone()).is_some() {
                    return Err(Error::UnprovenBuild);
                }
            } else if record["image"]["artifact_sha256"] == handoff["image"]["artifact_sha256"] {
                return Err(Error::UnprovenBuild);
            }
            if let Some(a) = first.as_deref() {
                manifest::same_build(a, &raw)?;
            }
            first = Some(raw);
            pins.extend([identity, proof]);
        }
        manifest::approval_inventory(&directory.deployed_names()?)?;
        pins.iter().try_for_each(PinnedFile::verify)?;
        Ok((pins, approved.ok_or(Error::UnprovenBuild)?))
    }

    /// 只查已按原身份校验过的归档 ELF，不产生安装、受理或派发许可。
    pub(super) fn observe_elf(directory: &Directory, handoff: &Value) -> Result<()> {
        Self::read(directory, CLOSURE, Format::Elf)?.verify(handoff, Format::Elf)
    }

    pub(super) fn pin_retained(directory: &Directory) -> Result<Vec<PinnedFile>> {
        [SOURCE, LOCK, GRAPH, COMPILER, CLOSURE]
            .into_iter()
            .chain(cfg!(target_os = "macos").then_some(manifest::NAME))
            .map(|name| directory.pin(name, Access::Record))
            .collect()
    }

    fn read(directory: &Directory, closure_name: &str, format: Format) -> Result<Self> {
        Ok(Self {
            approval: Vec::new(),
            builder: if format == Format::Mac {
                Some(directory.read(manifest::NAME, Access::Record, manifest::LIMIT)?)
            } else {
                None
            },
            snapshot: directory.read(SOURCE, Access::Record, LIMIT)?,
            lock: directory.read(LOCK, Access::Record, LIMIT)?,
            graph: directory.read(GRAPH, Access::Record, LIMIT)?,
            compiler: directory.read(COMPILER, Access::Record, LIMIT)?,
            closure: directory.read(closure_name, Access::Record, LIMIT)?,
        })
    }

    pub(super) fn retain(&self, directory: &Directory) -> Result<()> {
        if let Some(bytes) = &self.builder {
            directory.create(manifest::NAME, bytes, Access::Record)?;
        }
        for (name, bytes) in [
            (SOURCE, self.snapshot.as_slice()),
            (LOCK, self.lock.as_slice()),
            (GRAPH, self.graph.as_slice()),
            (COMPILER, self.compiler.as_slice()),
            (CLOSURE, self.closure.as_slice()),
        ] {
            directory.create(name, bytes, Access::Record)?;
        }
        Ok(())
    }

    fn verify(&self, handoff: &Value, format: Format) -> Result<()> {
        let target = text(&handoff["image"], "target")?;
        if !format.matches(
            handoff["schema_version"].as_u64(),
            handoff["contract"].as_str(),
            target,
        ) {
            return Err(Error::UnprovenBuild);
        }
        let source = &handoff["source"];
        let lock_sha = hash(&self.lock);
        let source_sha = source_fingerprint(&self.snapshot, &lock_sha)?;
        let closure = parse_fields(&self.closure, "=")?;
        if closure.len() != FIELD_COUNT
            || closure.get("development_store").copied() != super::diagnostic::DEVELOPMENT_STORE
            || !FIELDS.iter().all(|key| closure.contains_key(key))
        {
            return Err(Error::UnprovenBuild);
        }
        let compiler_sha = hash(&self.compiler);
        let compiler = if format == Format::Mac {
            manifest::verify_builder(
                self.builder.as_deref().ok_or(Error::UnprovenBuild)?,
                target,
                closure.get("builder_sha256").ok_or(Error::UnprovenBuild)?,
                &self.compiler,
                APPROVED_BUILDER,
            )?
        } else {
            let builder = manifest::archived_builder(target)?;
            if closure.get("image") != Some(&builder.image)
                || ((super::diagnostic::ENABLED || target == manifest::AMD64.target)
                    && compiler_sha != builder.compiler)
            {
                return Err(Error::UnprovenBuild);
            }
            manifest::compiler_identity(&self.compiler, target, format)?
        };
        let profile = super::diagnostic::profile(match closure["post_link"] {
            "none" => false,
            "strip--strip-all" => true,
            _ => return Err(Error::UnprovenBuild),
        })?;
        let features =
            super::diagnostic::arguments(closure.get("diagnostic_scope").copied(), &self.graph)?;
        let expected_arguments = format!(
            "rustc --locked --offline --target {target} --release -p onlyalpha{features} --bin OnlyAlpha -- -C strip=none"
        );
        if closure["repository"] != "OnlyAlpha"
            || closure["repository"] != source["repository"]
            || closure["source_snapshot"] != source_sha
            || closure["source_snapshot"] != source["source_sha256"]
            || closure["source_revision"] != source["revision"]
            || closure["cargo_lock"] != lock_sha
            || closure["cargo_lock"] != source["cargo_lock_sha256"]
            || self.graph.is_empty()
            || closure["cargo_target_graph"] != hash(&self.graph)
            || closure["rustc_metadata"] != compiler_sha
            || closure["target"] != target
            || closure["toolchain"] != compiler
            || closure["toolchain"] != source["toolchain"]
            || closure["cargo_arguments"] != expected_arguments
            || source["build_profile"] != profile
            || hash(&self.closure) != source["closure_sha256"]
        {
            return Err(Error::UnprovenBuild);
        }
        Ok(())
    }
}

fn source_fingerprint(bytes: &[u8], lock_sha: &str) -> Result<String> {
    let snapshot = parse_record(bytes, LIMIT).map_err(|_| Error::UnprovenBuild)?;
    exact_fields(&snapshot, &["id", "files", "exclusions"])?;
    let files = snapshot["files"].as_object().ok_or(Error::UnprovenBuild)?;
    if files.len() > 10_000 || files.is_empty() {
        return Err(Error::UnprovenBuild);
    }
    for (path, record) in files {
        let (mode, sha) = record
            .as_str()
            .and_then(|value| value.split_once(':'))
            .ok_or(Error::UnprovenBuild)?;
        if path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || path.chars().any(char::is_control)
            || mode.len() != 3
            || !mode.bytes().all(|byte| matches!(byte, b'0'..=b'7'))
            || !is_digest(sha)
            || (path == "Cargo.lock" && sha != lock_sha)
        {
            return Err(Error::UnprovenBuild);
        }
    }
    let source = digest(&snapshot["files"])?;
    if !files.contains_key("Cargo.lock") || snapshot["id"] != source {
        return Err(Error::UnprovenBuild);
    }
    Ok(source)
}
