use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

use onlyalpha_json::Value;
use rustix::fs;

use crate::storage::protected_files::{
    ProtectedDirectory, ProtectedFileError, Publish, read_bounded,
};

use super::{Error, LIMIT, MAX_ENTRIES, Result, canonical};

pub(super) struct Directory(ProtectedDirectory);

impl Directory {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Ok(Self(ProtectedDirectory::open_root(path)?))
    }

    pub(super) fn child(&self, name: &str) -> Result<Self> {
        Ok(Self(self.0.open_dir(name)?))
    }

    pub(super) fn nested(&self, names: &[&str]) -> Result<Self> {
        let mut directory = self.0.clone();
        for name in names {
            directory = directory.open_dir(name)?;
        }
        Ok(Self(directory))
    }

    pub(super) fn create_child(&self, name: &str, fresh: bool) -> Result<Self> {
        let child = if fresh {
            self.0.create_dir(name)?
        } else {
            self.0.ensure_dir(name)?
        };
        child.sync_chain()?;
        Ok(Self(child))
    }

    pub(super) fn create_nested(&self, names: &[&str]) -> Result<Self> {
        let mut directory = self.0.clone();
        for name in names {
            directory = directory.ensure_dir(name)?;
        }
        directory.sync_chain()?;
        Ok(Self(directory))
    }

    pub(super) fn verify(&self) -> Result<()> {
        Ok(self.0.verify()?)
    }

    pub(super) fn sync(&self) -> Result<()> {
        Ok(self.0.sync_chain()?)
    }

    pub(super) fn names(&self) -> Result<Vec<String>> {
        self.0.verify()?;
        let mut names = Vec::new();
        for entry in fs::Dir::read_from(&self.0).map_err(|_| Error::Unavailable)? {
            let entry = entry.map_err(|_| Error::Unavailable)?;
            let name = entry.file_name().to_str().map_err(|_| Error::Invalid)?;
            if matches!(name, "." | "..") {
                continue;
            }
            if names.len() == MAX_ENTRIES {
                return Err(Error::Unavailable);
            }
            names.push(name.to_owned());
        }
        names.sort_unstable();
        self.0.verify()?;
        Ok(names)
    }

    pub(super) fn read(&self, name: &str) -> Result<Value> {
        let mut file = self.0.open_file(name)?;
        let before = fs::fstat(&file).map_err(|_| Error::Unavailable)?;
        let raw = read_bounded(&mut file, LIMIT)?;
        let after = fs::fstat(&file).map_err(|_| Error::Unavailable)?;
        self.0.verify_file(name, &file)?;
        if before.st_mode & 0o777 != 0o400
            || before.st_mode != after.st_mode
            || before.st_size != after.st_size
            || before.st_ctime != after.st_ctime
            || before.st_ctime_nsec != after.st_ctime_nsec
        {
            return Err(Error::Invalid);
        }
        let value = super::parse(&raw)?;
        if canonical(&value)?.as_bytes() != raw {
            return Err(Error::Invalid);
        }
        Ok(value)
    }

    pub(super) fn write_new(&self, name: &str, value: &Value) -> Result<()> {
        let raw = canonical(value)?;
        let mut file = self.0.write_new(name)?;
        file.write_all(raw.as_bytes())
            .map_err(|_| Error::Unavailable)?;
        fs::fchmod(&file, fs::Mode::RUSR).map_err(|_| Error::Unavailable)?;
        file.sync_all().map_err(|_| Error::Unavailable)?;
        self.sync()
    }

    pub(super) fn rename_new(&self, source: &str, target: &str) -> Result<()> {
        match self.0.publish(source, target)? {
            Publish::Published => self.sync().map_err(|_| Error::OutcomeUnknown),
            Publish::AlreadyExists => Err(Error::Conflict),
        }
    }

    /// Publish the directory and its one canonical member as one operation.
    pub(super) fn put(&self, name: &str, leaf: &str, value: &Value) -> Result<()> {
        match self.child(name) {
            Ok(prior) => return verify_put(&prior, leaf, value),
            Err(Error::Missing) => {}
            Err(error) => return Err(error),
        }
        let stage_name = format!(".stage-{}", random_hex()?);
        let stage = self.create_child(&stage_name, true)?;
        stage.write_new(leaf, value)?;
        match self.rename_new(&stage_name, name) {
            Ok(()) => self
                .child(name)
                .and_then(|child| verify_put(&child, leaf, value))
                .map_err(|_| Error::OutcomeUnknown),
            Err(Error::Conflict) => verify_put(&self.child(name)?, leaf, value),
            Err(error) => Err(error),
        }
    }

    pub(super) fn lock(&self, name: &str, create: bool) -> Result<Barrier> {
        let file = self.0.lock_file(name, true, create)?;
        let held = Barrier {
            directory: Self(self.0.clone()),
            name: name.to_owned(),
            file,
        };
        held.verify()?;
        Ok(held)
    }

    pub(super) fn create_lock(&self, name: &str) -> Result<()> {
        let file = self.0.write_new(name)?;
        file.sync_all().map_err(|_| Error::Unavailable)?;
        self.sync()
    }

    pub(super) fn verify_lock(&self, name: &str) -> Result<()> {
        let file = self.0.open_file(name)?;
        require_writable_lock(&file)?;
        Ok(self.0.verify_file(name, &file)?)
    }
}

pub(super) struct Barrier {
    pub(super) directory: Directory,
    name: String,
    file: File,
}

impl Barrier {
    pub(super) fn verify(&self) -> Result<()> {
        require_writable_lock(&self.file)?;
        Ok(self.directory.0.verify_file(&self.name, &self.file)?)
    }
}

fn require_writable_lock(file: &File) -> Result<()> {
    let stat = fs::fstat(file).map_err(|_| Error::Unavailable)?;
    if stat.st_mode & 0o777 != 0o600 {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn verify_put(child: &Directory, leaf: &str, value: &Value) -> Result<()> {
    if child.names()? != [leaf] || child.read(leaf)? != *value {
        return Err(Error::Conflict);
    }
    child.sync().map_err(|_| Error::OutcomeUnknown)
}

pub(super) fn random_hex() -> Result<String> {
    let mut bytes = [0_u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|_| Error::Unavailable)?;
    Ok(bytes
        .into_iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

impl From<ProtectedFileError> for Error {
    fn from(error: ProtectedFileError) -> Self {
        match error {
            ProtectedFileError::Missing => Self::Missing,
            ProtectedFileError::Invalid => Self::Invalid,
            ProtectedFileError::OutcomeUnknown => Self::OutcomeUnknown,
            _ => Self::Unavailable,
        }
    }
}
