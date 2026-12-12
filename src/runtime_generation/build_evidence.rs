//! Independently recomputable release inputs for the retained native image.

use std::{collections::BTreeMap, path::Path};

use onlyalpha_json::{Value, parse_record};

use super::{
    Error, LIMIT, Result, digest, exact_fields, hash, is_digest, lower_hex, parse_line,
    storage::{Access, Directory},
    text,
};

pub(super) const CONTRACT: &str = "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V2";
const BUILDER_IMAGE: &str = "docker.io/library/rust@sha256:0a555e8b51945db91fd7b8411b4272bb5b8bfa04261d31eaeb2ada564bc02632";
const SOURCE: &str = "source-snapshot.json";
const LOCK: &str = "cargo-lock.txt";
const GRAPH: &str = "cargo-closure.txt";
const COMPILER: &str = "rustc-version.txt";
const CLOSURE: &str = "build-closure.txt";
const FIELDS: &[&str] = &[
    "image",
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
        let witness = Self::read(&directory, &format!("{stem}.closure"))?;
        witness.verify(expected)?;
        Ok(witness)
    }

    pub(super) fn verify_retained(directory: &Directory, handoff: &Value) -> Result<()> {
        Self::read(directory, CLOSURE)?.verify(handoff)
    }

    fn read(directory: &Directory, closure_name: &str) -> Result<Self> {
        Ok(Self {
            snapshot: directory.read(SOURCE, Access::Record, LIMIT)?,
            lock: directory.read(LOCK, Access::Record, LIMIT)?,
            graph: directory.read(GRAPH, Access::Record, LIMIT)?,
            compiler: directory.read(COMPILER, Access::Record, LIMIT)?,
            closure: directory.read(closure_name, Access::Record, LIMIT)?,
        })
    }

    pub(super) fn retain(&self, directory: &Directory) -> Result<()> {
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

    fn verify(&self, handoff: &Value) -> Result<()> {
        if handoff["schema_version"] != 2 || handoff["contract"] != CONTRACT {
            return Err(Error::UnprovenBuild);
        }
        let source = &handoff["source"];
        let target = text(&handoff["image"], "target")?;
        let lock_sha = hash(&self.lock);
        let source_sha = source_fingerprint(&self.snapshot, &lock_sha)?;
        let closure = parse_fields(&self.closure, "=")?;
        if closure.len() != FIELDS.len() || !FIELDS.iter().all(|key| closure.contains_key(key)) {
            return Err(Error::UnprovenBuild);
        }
        let profile = match closure["post_link"] {
            "none" => "release-strip-none",
            "strip--strip-all" => "release-strip-symbols",
            _ => return Err(Error::UnprovenBuild),
        };
        let compiler = compiler_identity(&self.compiler, target)?;
        let expected_arguments = format!(
            "rustc --locked --offline --target {target} --release -p onlyalpha --bin OnlyAlpha -- -C strip=none"
        );
        if closure["image"] != BUILDER_IMAGE
            || closure["repository"] != "OnlyAlpha"
            || closure["repository"] != source["repository"]
            || closure["source_snapshot"] != source_sha
            || closure["source_snapshot"] != source["source_sha256"]
            || closure["source_revision"] != source["revision"]
            || closure["cargo_lock"] != lock_sha
            || closure["cargo_lock"] != source["cargo_lock_sha256"]
            || self.graph.is_empty()
            || closure["cargo_target_graph"] != hash(&self.graph)
            || closure["rustc_metadata"] != hash(&self.compiler)
            || closure["target"] != target
            || closure["toolchain"] != compiler
            || closure["toolchain"] != source["toolchain"]
            || closure["cargo_arguments"] != expected_arguments
            || profile != source["build_profile"]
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

fn parse_fields<'a>(bytes: &'a [u8], separator: &str) -> Result<BTreeMap<&'a str, &'a str>> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::UnprovenBuild)?;
    let text = text.strip_suffix('\n').ok_or(Error::UnprovenBuild)?;
    let mut fields = BTreeMap::new();
    for line in text.split('\n') {
        let (key, value) = line.split_once(separator).ok_or(Error::UnprovenBuild)?;
        if key.is_empty() || value.is_empty() || fields.insert(key, value).is_some() {
            return Err(Error::UnprovenBuild);
        }
    }
    Ok(fields)
}

fn compiler_identity(bytes: &[u8], target: &str) -> Result<String> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::UnprovenBuild)?;
    let (first, metadata) = text.split_once('\n').ok_or(Error::UnprovenBuild)?;
    let fields = parse_fields(metadata.as_bytes(), ": ")?;
    let commit = fields
        .get("commit-hash")
        .filter(|sha| sha.len() == 40 && lower_hex(sha))
        .ok_or(Error::UnprovenBuild)?;
    let release = fields.get("release").ok_or(Error::UnprovenBuild)?;
    let env = target.rsplit('-').next().ok_or(Error::UnprovenBuild)?;
    if fields.get("host") != Some(&target)
        || fields.get("binary") != Some(&"rustc")
        || !first.starts_with(&format!("rustc {release} ({} ", &commit[..9]))
    {
        return Err(Error::UnprovenBuild);
    }
    Ok(format!("rustc-{release}-{}-{env}", &commit[..9]))
}
