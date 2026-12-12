//! Generation publication rules over the Backend's protected filesystem.

use std::{ffi::OsStr, fs::File, io::Write, os::fd::AsFd, path::Path};

use rustix::fs::{self, Mode, RawMode, Stat};

use crate::storage::protected_files::{
    ProtectedDirectory, ProtectedFileError, Publish, read_bounded,
};

use super::{Error, Result};

#[derive(Clone, Copy)]
pub(super) enum Access {
    Ledger,
    Record,
    Executable,
}

impl Access {
    fn mode(self) -> RawMode {
        match self {
            Self::Ledger => 0o600,
            Self::Record => 0o400,
            Self::Executable => 0o500,
        }
    }
}

pub(super) struct Directory(ProtectedDirectory);

impl Directory {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Ok(Self(ProtectedDirectory::open_root(path)?))
    }

    pub(super) fn child(&self, name: &OsStr) -> Result<Self> {
        Ok(Self(self.0.open_dir(name.to_str().ok_or(Error::Invalid)?)?))
    }

    pub(super) fn open_path(&self, components: &[&str], create: bool) -> Result<Self> {
        let mut current = self.0.clone();
        for name in components {
            current = if create {
                current.ensure_dir(name)?
            } else {
                current.open_dir(name)?
            };
        }
        Ok(Self(current))
    }

    pub(super) fn require_private(&self) -> Result<()> {
        self.0.verify()?;
        let stat = fs::fstat(&self.0)?;
        if stat.st_mode & 0o777 != 0o700 {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(super) fn require_same(&self, other: &Self) -> Result<()> {
        if same_inode(&self.0, &other.0)? {
            Ok(())
        } else {
            Err(Error::Corrupt)
        }
    }

    pub(super) fn read(&self, name: &str, access: Access, limit: usize) -> Result<Vec<u8>> {
        let mut file = self.0.open_file(name)?;
        let before = fs::fstat(&file)?;
        if before.st_mode & 0o777 != access.mode() {
            return Err(Error::Corrupt);
        }
        let bytes = read_bounded(&mut file, limit)?;
        let after = fs::fstat(&file)?;
        if !same_stat(&before, &after) {
            return Err(Error::Corrupt);
        }
        self.0.verify_file(name, &file)?;
        Ok(bytes)
    }

    pub(super) fn verify_file(&self, name: &str, access: Access, held: &File) -> Result<()> {
        if fs::fstat(held)?.st_mode & 0o777 != access.mode() {
            return Err(Error::Corrupt);
        }
        self.0.verify_file(name, held)?;
        Ok(())
    }

    /// Confirm the bytes and durability of the same inode across directory sync.
    pub(super) fn confirm_record(&self, name: &str, expected: &[u8]) -> Result<()> {
        let mut file = self.0.open_file(name)?;
        let before = fs::fstat(&file)?;
        self.verify_file(name, Access::Record, &file)?;
        if read_bounded(&mut file, expected.len())? != expected {
            return Err(Error::Corrupt);
        }
        file.sync_all()?;
        self.sync_publication()?;
        self.verify_file(name, Access::Record, &file)?;
        if !same_stat(&before, &fs::fstat(&file)?) {
            return Err(Error::Corrupt);
        }
        Ok(())
    }

    pub(super) fn lock(&self, exclusive: bool) -> Result<File> {
        let lock = self
            .0
            .lock_file(".generation-authority.lock", exclusive, false)?;
        self.verify_file(".generation-authority.lock", Access::Ledger, &lock)?;
        Ok(lock)
    }

    pub(super) fn record_names(&self) -> Result<Vec<String>> {
        self.0.verify()?;
        let mut names = Vec::new();
        let mut seen = 0;
        for entry in fs::Dir::read_from(&self.0)? {
            let entry = entry?;
            let raw = entry.file_name().to_bytes();
            if matches!(raw, b"." | b"..") {
                continue;
            }
            seen += 1;
            if seen > 32 {
                return Err(Error::Limit);
            }
            let name = std::str::from_utf8(raw).map_err(|_| Error::Corrupt)?;
            if name
                .strip_prefix(".generation-stage-")
                .is_some_and(|suffix| suffix.len() == 32 && super::lower_hex(suffix))
            {
                continue;
            }
            names.push(name.to_owned());
        }
        self.0.verify()?;
        Ok(names)
    }

    pub(super) fn create(&self, name: &str, bytes: &[u8], access: Access) -> Result<()> {
        let mut file = self.0.write_new(name)?;
        file.write_all(bytes)?;
        fs::fchmod(&file, Mode::from_raw_mode(access.mode()))?;
        file.sync_all()?;
        Ok(())
    }

    pub(super) fn publish_directory(
        &self,
        name: &str,
        populate: impl FnOnce(&Directory) -> Result<()>,
    ) -> Result<()> {
        let staging = staging_name()?;
        let staged = Self(self.0.create_dir(&staging)?);
        populate(&staged)?;
        staged.0.sync_chain()?;
        self.publish(&staging, name)?;
        self.child(OsStr::new(name))
            .and_then(|visible| staged.require_same(&visible))
            .map_err(|_| Error::OutcomeUnknown)
    }

    pub(super) fn put(&self, name: &str, bytes: &[u8], access: Access, limit: usize) -> Result<()> {
        match self.read(name, access, limit) {
            Ok(prior) if prior == bytes => return self.sync_publication(),
            Ok(_) => return Err(Error::Corrupt),
            Err(Error::Missing) => {}
            Err(error) => return Err(error),
        }
        let staging = staging_name()?;
        self.create(&staging, bytes, access)?;
        self.publish(&staging, name)
    }

    fn publish(&self, staging: &str, name: &str) -> Result<()> {
        match self.0.publish(staging, name)? {
            Publish::Published => self.sync_publication(),
            Publish::AlreadyExists => Err(Error::CommandConflict),
        }
    }

    pub(super) fn replace_ledger(&self, bytes: &[u8]) -> Result<()> {
        let staging = staging_name()?;
        self.create(&staging, bytes, Access::Ledger)?;
        self.0.verify()?;
        fs::renameat(
            &self.0,
            staging.as_str(),
            &self.0,
            "generation-events.jsonl",
        )
        .map_err(|_| Error::OutcomeUnknown)?;
        self.sync_publication()
    }

    fn sync_publication(&self) -> Result<()> {
        self.0.sync_chain().map_err(|_| Error::OutcomeUnknown)
    }
}

impl From<ProtectedFileError> for Error {
    fn from(error: ProtectedFileError) -> Self {
        match error {
            ProtectedFileError::Missing => Self::Missing,
            ProtectedFileError::Invalid => Self::Corrupt,
            ProtectedFileError::BudgetExceeded => Self::Limit,
            ProtectedFileError::Busy => Self::Busy,
            ProtectedFileError::Unavailable => Self::Unavailable,
            ProtectedFileError::OutcomeUnknown => Self::OutcomeUnknown,
        }
    }
}

pub(super) fn same_stat(left: &Stat, right: &Stat) -> bool {
    left.st_dev == right.st_dev
        && left.st_ino == right.st_ino
        && left.st_size == right.st_size
        && left.st_mtime == right.st_mtime
        && left.st_mtime_nsec == right.st_mtime_nsec
        && left.st_ctime == right.st_ctime
        && left.st_ctime_nsec == right.st_ctime_nsec
}

fn same_inode(left: impl AsFd, right: impl AsFd) -> Result<bool> {
    let left = fs::fstat(left)?;
    let right = fs::fstat(right)?;
    Ok(left.st_dev == right.st_dev && left.st_ino == right.st_ino)
}

pub(super) fn staging_name() -> Result<String> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
    let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(".generation-stage-{suffix}"))
}
