//! Deployment-pinned historical source components and request-scoped file access.
use super::{Error, Result, canonical, file_error, read};
use crate::{
    admission::AuthenticatedSubject,
    storage::{
        protected_files::{ProtectedDirectory, Publish},
        sha256_hex,
    },
};
use onlyalpha_json::{Value, json, parse_record};
use onlyalpha_wasm_host::frozen_source::{
    EXECUTION_WORLD, FrozenArtifact, FrozenObject, FrozenSource, VERIFIER_WORLD,
};
use std::{env, io::Write, path::PathBuf};

pub(crate) struct FrozenInstallation {
    pub(super) directory: ProtectedDirectory,
    pub(super) policy: Value,
}

pub(super) fn command_hash(
    subject: &AuthenticatedSubject,
    namespace: &str,
    kind: &str,
    body: &Value,
) -> Result<String> {
    Ok(canonical(&json!([
        "ONLYALPHA_DATA_SOURCE_COMMAND_V2",
        namespace,
        subject.id(),
        kind,
        body
    ]))?
    .1)
}

impl FrozenInstallation {
    pub(crate) fn open(namespace: &str, type_id: &str) -> Result<Self> {
        if type_id.is_empty()
            || type_id.len() > 128
            || !type_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_'))
        {
            return Err(Error::Invalid);
        }
        let path = PathBuf::from(
            env::var_os("ONLYALPHA_SOURCE_INSTALLATIONS").ok_or(Error::MissingEvidence)?,
        );
        let directory = ProtectedDirectory::open_root(&path)
            .and_then(|root| root.open_dir(type_id))
            .map_err(file_error)?;
        let policy = parse_record(
            &read(&directory, "installation.json", 64 * 1024)?,
            64 * 1024,
        )
        .map_err(|_| Error::Corrupt)?;
        if policy["schema_version"] != 2
            || policy["type_id"] != type_id
            || policy["semantic_store_id"] != namespace
            || policy["descriptor"]["world"] != EXECUTION_WORLD
            || policy["descriptor"]["verifier_world"] != VERIFIER_WORLD
        {
            return Err(Error::MissingEvidence);
        }
        Ok(Self { directory, policy })
    }

    pub(crate) fn authorize(&self, subject: &AuthenticatedSubject) -> Result<()> {
        if self.policy["configuration_operator"] != subject.id() {
            return Err(Error::Denied);
        }
        Ok(())
    }

    pub(crate) fn artifact(&self, role: &str, filename: &str) -> Result<(Vec<u8>, &str)> {
        let pin = self.policy["descriptor"]["artifacts"][role]
            .as_str()
            .ok_or(Error::Corrupt)?;
        let bytes = read(&self.directory, filename, 16 * 1024 * 1024)?;
        if sha256_hex(&bytes) != pin {
            return Err(Error::MissingEvidence);
        }
        Ok((bytes, pin))
    }

    fn allowed(&self, config: &Value) -> Result<()> {
        if !self.policy["configurations"]
            .as_array()
            .ok_or(Error::Corrupt)?
            .contains(config)
        {
            return Err(Error::Denied);
        }
        Ok(())
    }

    pub(crate) fn session(&self, config: &Value) -> Result<FrozenSource> {
        self.allowed(config)?;
        let (execution, exec_pin) = self.artifact("execution", "component.wasm")?;
        let (verifier, verify_pin) = self.artifact("verifier", "verifier.wasm")?;
        let plugin = self.policy["descriptor"]["plugin_id"]
            .as_str()
            .ok_or(Error::Corrupt)?;
        let source = FrozenSource::install(
            FrozenArtifact {
                bytes: &execution,
                sha256: exec_pin,
            },
            FrozenArtifact {
                bytes: &verifier,
                sha256: verify_pin,
            },
            plugin,
            config,
        )
        .map_err(|_| Error::MissingEvidence)?;
        if source.profile()["version"] != self.policy["descriptor"]["version"] {
            return Err(Error::Conflict);
        }
        Ok(source)
    }

    pub(super) fn verify(&self, config: &Value) -> Result<Value> {
        let session = self.session(config)?;
        let mut checked = json!({"configuration":config,"descriptor":self.policy["descriptor"],"profile":session.profile()});
        if self.policy["descriptor"].get("history").is_some() {
            checked["history_profile"] = self.verify_history(config, session.profile())?;
        }
        Ok(checked)
    }

    // Publication already proved the two WIT worlds, configuration and created profile.
    // Reentry checks the current files against that same immutable publication.
    pub(crate) fn verify_original(&self, original: &Value) -> Result<()> {
        self.allowed(&original["installation"]["configuration"])?;
        if self.policy["descriptor"] != original["installation"]["descriptor"] {
            return Err(Error::MissingEvidence);
        }
        self.artifact("execution", "component.wasm")?;
        self.artifact("verifier", "verifier.wasm")?;
        if self.policy["descriptor"].get("history").is_some() {
            self.verify_history_artifacts()?;
        }
        Ok(())
    }

    /// Retained input belongs to the paired market-data store. Guest binaries, installation
    /// policy and authorized input paths can all remain on read-only mounts.
    pub(super) fn capture_directory(&self, name: &str, create: bool) -> Result<ProtectedDirectory> {
        let path = PathBuf::from(
            env::var_os("ONLYALPHA_SEMANTIC_STORE_ROOT").ok_or(Error::MissingEvidence)?,
        );
        let data = ProtectedDirectory::open_root(&path)
            .and_then(|d| d.open_dir("market-data"))
            .map_err(file_error)?;
        let open = |parent: &ProtectedDirectory, part: &str| {
            if create {
                parent.ensure_dir(part)
            } else {
                parent.open_dir(part)
            }
        };
        let store = open(&data, "source-captures").map_err(file_error)?;
        let scope = open(
            &store,
            self.policy["semantic_store_id"]
                .as_str()
                .ok_or(Error::Corrupt)?,
        )
        .map_err(file_error)?;
        open(&scope, name).map_err(file_error)
    }

    pub(crate) fn original_objects(&self, config: &Value) -> Result<Vec<FrozenObject>> {
        self.allowed(config)?;
        self.reopen(config)
    }

    fn reopen(&self, config: &Value) -> Result<Vec<FrozenObject>> {
        let retained = self.capture_directory("originals", false)?;
        let mut remaining = 8 * 1024 * 1024;
        let manifest = config["objects"]
            .as_object()
            .filter(|m| !m.is_empty() && m.len() <= 8)
            .ok_or(Error::Invalid)?;
        manifest
            .iter()
            .map(|(role, pin)| {
                let pin = pin.as_str().ok_or(Error::Corrupt)?;
                let bytes = read(&retained, pin, remaining)?;
                if bytes.is_empty() || sha256_hex(&bytes) != pin {
                    return Err(Error::Corrupt);
                }
                remaining -= bytes.len();
                Ok(FrozenObject {
                    role: role.clone(),
                    sha256: pin.to_owned(),
                    bytes,
                })
            })
            .collect()
    }

    pub(crate) fn objects(&self, config: &Value, paths: &Value) -> Result<Vec<FrozenObject>> {
        self.allowed(config)?;
        self.capture(config, paths)
    }

    /// Reference roles are separate from the BAR configuration allow-list.
    /// Resolve the role under the original descriptor before touching any files.
    pub(crate) fn reference_objects(
        &self,
        role: &str,
        paths: Option<&Value>,
    ) -> Result<Vec<FrozenObject>> {
        let config = &self.policy["descriptor"]["references"]["configurations"][role];
        if !matches!(role, "MARK" | "INDEX" | "FUNDING") || config["kind"] != role {
            return Err(Error::Denied);
        }
        match paths {
            Some(paths) => self.capture(config, paths),
            None => self.reopen(config),
        }
    }

    fn capture(&self, config: &Value, paths: &Value) -> Result<Vec<FrozenObject>> {
        let manifest = config["objects"]
            .as_object()
            .filter(|m| !m.is_empty() && m.len() <= 8)
            .ok_or(Error::Invalid)?;
        let paths = paths
            .as_object()
            .filter(|p| p.len() == manifest.len())
            .ok_or(Error::Invalid)?;
        let input = self.directory.open_dir("input").map_err(file_error)?;
        let retained = self.capture_directory("originals", true)?;
        let mut objects = Vec::with_capacity(manifest.len());
        let mut remaining = 8 * 1024 * 1024;
        for (role, pin) in manifest {
            let pin = pin
                .as_str()
                .filter(|s| {
                    s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
                .ok_or(Error::Invalid)?;
            let name = paths
                .get(role)
                .and_then(Value::as_str)
                .ok_or(Error::Invalid)?;
            let bytes = read(&input, name, remaining)?;
            if bytes.is_empty() || sha256_hex(&bytes) != pin {
                return Err(Error::Conflict);
            }
            remaining -= bytes.len();
            retain(&retained, pin, &bytes)?;
            objects.push(FrozenObject {
                role: role.clone(),
                sha256: pin.to_owned(),
                bytes,
            });
        }
        Ok(objects)
    }
}

pub(super) fn retain(directory: &ProtectedDirectory, pin: &str, bytes: &[u8]) -> Result<()> {
    if !directory.exists(pin).map_err(file_error)? {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| Error::Unavailable)?;
        let name = format!(".capture-{}", sha256_hex(&nonce));
        let mut file = directory.write_new(&name).map_err(file_error)?;
        file.write_all(bytes).map_err(|_| Error::Unavailable)?;
        file.sync_all().map_err(|_| Error::Unavailable)?;
        directory.verify_file(&name, &file).map_err(file_error)?;
        match directory.publish(&name, pin).map_err(file_error)? {
            Publish::Published => {}
            Publish::AlreadyExists => directory
                .discard_staging(&name, &file)
                .map_err(file_error)?,
        }
    }
    if read(directory, pin, bytes.len())? != bytes {
        return Err(Error::Corrupt);
    }
    directory.sync_chain().map_err(file_error)
}
