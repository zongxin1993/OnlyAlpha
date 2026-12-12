//! Descriptor-relative access to explicitly provisioned, owner-only storage.

use rustix::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    fs::{self, AtFlags, FileType, FlockOperation, Mode, OFlags, RenameFlags, Stat},
    io::Errno,
};
use std::{
    ffi::OsStr,
    fs::File,
    io::{Read, Seek, SeekFrom},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProtectedFileError {
    Missing,
    Invalid,
    BudgetExceeded,
    Busy,
    Unavailable,
    OutcomeUnknown,
}

type Result<T> = std::result::Result<T, ProtectedFileError>;
use ProtectedFileError as Error;

#[derive(Clone)]
pub(crate) struct ProtectedDirectory(Arc<Directory>);

struct Directory {
    fd: OwnedFd,
    location: Location,
}

enum Location {
    Root(PathBuf),
    Child(ProtectedDirectory, String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Publish {
    Published,
    AlreadyExists,
}

const DIRECTORY_FLAGS: OFlags = OFlags::DIRECTORY
    .union(OFlags::RDONLY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const FILE_FLAGS: OFlags = OFlags::NOFOLLOW
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

impl ProtectedDirectory {
    pub(crate) fn open_root(path: &Path) -> Result<Self> {
        Ok(Self(Arc::new(Directory {
            fd: open_root(path)?,
            location: Location::Root(path.to_owned()),
        })))
    }

    pub(crate) fn open_dir(&self, name: &str) -> Result<Self> {
        self.verify()?;
        Ok(Self(Arc::new(Directory {
            fd: open_child(self, name.as_ref())?,
            location: Location::Child(self.clone(), name.to_owned()),
        })))
    }

    pub(crate) fn create_dir(&self, name: &str) -> Result<Self> {
        self.verify()?;
        component(name.as_ref())?;
        fs::mkdirat(self, name, Mode::from_raw_mode(0o700)).map_err(file_error)?;
        self.open_dir(name)
    }

    pub(crate) fn ensure_dir(&self, name: &str) -> Result<Self> {
        self.verify()?;
        component(name.as_ref())?;
        match fs::mkdirat(self, name, Mode::from_raw_mode(0o700)) {
            Ok(()) | Err(Errno::EXIST) => self.open_dir(name),
            Err(error) => Err(file_error(error)),
        }
    }

    pub(crate) fn verify(&self) -> Result<()> {
        let reopened = match &self.0.location {
            Location::Root(path) => open_root(path),
            Location::Child(parent, name) => {
                parent.verify()?;
                open_child(parent, name.as_ref())
            }
        }
        .map_err(|error| {
            if error == Error::Missing {
                Error::Invalid
            } else {
                error
            }
        })?;
        if !same_file(self, &reopened)? {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(crate) fn open_file(&self, name: &str) -> Result<File> {
        self.file(name, OFlags::RDONLY)
    }

    pub(crate) fn write_new(&self, name: &str) -> Result<File> {
        self.file(name, OFlags::RDWR | OFlags::CREATE | OFlags::EXCL)
    }

    fn file(&self, name: &str, flags: OFlags) -> Result<File> {
        self.verify()?;
        component(name.as_ref())?;
        let fd = fs::openat(self, name, flags | FILE_FLAGS, Mode::from_raw_mode(0o600))
            .map_err(file_error)?;
        let stat = fs::fstat(&fd).map_err(file_error)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || stat.st_nlink != 1
            || !is_private(&stat)
        {
            return Err(Error::Invalid);
        }
        Ok(File::from(fd))
    }

    pub(crate) fn lock_file(&self, name: &str, exclusive: bool, create: bool) -> Result<File> {
        let flags = if create {
            OFlags::RDWR | OFlags::CREATE
        } else {
            OFlags::RDONLY
        };
        let file = self.file(name, flags)?;
        let operation = if exclusive {
            FlockOperation::NonBlockingLockExclusive
        } else {
            FlockOperation::NonBlockingLockShared
        };
        fs::flock(&file, operation).map_err(|error| match error {
            Errno::WOULDBLOCK => Error::Busy,
            _ => file_error(error),
        })?;
        self.verify_file(name, &file)?;
        Ok(file)
    }

    pub(crate) fn verify_file(&self, name: &str, original: &File) -> Result<()> {
        if !same_file(original, &self.open_file(name)?)? {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    pub(crate) fn exists(&self, name: &str) -> Result<bool> {
        self.verify()?;
        component(name.as_ref())?;
        match fs::statat(self, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(file_error(error)),
        }
    }

    /// Publish within this exact directory. The owner syncs its full chain
    /// before acknowledging publication and checks a winner's immutable body.
    pub(crate) fn publish(&self, staging: &str, name: &str) -> Result<Publish> {
        self.verify()?;
        component(staging.as_ref())?;
        component(name.as_ref())?;
        match fs::renameat_with(self, staging, self, name, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(Publish::Published),
            Err(Errno::EXIST) => Ok(Publish::AlreadyExists),
            Err(_) => Err(Error::OutcomeUnknown),
        }
    }

    /// A concurrent publisher retained the same original. Remove only our verified staging inode.
    pub(crate) fn discard_staging(&self, name: &str, file: &File) -> Result<()> {
        self.verify_file(name, file)?;
        fs::unlinkat(self, name, AtFlags::empty()).map_err(file_error)
    }

    /// Re-establish durability of the whole publication path, including the
    /// case where a prior writer stopped just after a successful rename.
    pub(crate) fn sync_chain(&self) -> Result<()> {
        self.verify()?;
        fs::fsync(self).map_err(file_error)?;
        if let Location::Child(parent, _) = &self.0.location {
            parent.sync_chain()?;
        }
        self.verify()
    }
}

impl AsFd for ProtectedDirectory {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.fd.as_fd()
    }
}

pub(crate) fn read_bounded(file: &mut File, budget: usize) -> Result<Vec<u8>> {
    let size = usize::try_from(file.metadata().map_err(|_| Error::Unavailable)?.len())
        .map_err(|_| Error::BudgetExceeded)?;
    if size > budget {
        return Err(Error::BudgetExceeded);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|_| Error::Unavailable)?;
    let mut bytes = Vec::new();
    file.take(
        u64::try_from(budget)
            .map_err(|_| Error::BudgetExceeded)?
            .saturating_add(1),
    )
    .read_to_end(&mut bytes)
    .map_err(|_| Error::Unavailable)?;
    if bytes.len() != size {
        return Err(if bytes.len() > budget {
            Error::BudgetExceeded
        } else {
            Error::Invalid
        });
    }
    Ok(bytes)
}

fn open_root(path: &Path) -> Result<OwnedFd> {
    if !path.is_absolute()
        || path
            .as_os_str()
            .as_bytes()
            .split(|byte| *byte == b'/')
            .any(|part| matches!(part, b"." | b".."))
    {
        return Err(Error::Invalid);
    }
    let mut fd = fs::open("/", DIRECTORY_FLAGS, Mode::empty()).map_err(file_error)?;
    for component in path.components().skip(1) {
        let Component::Normal(name) = component else {
            return Err(Error::Invalid);
        };
        fd = fs::openat(&fd, name, DIRECTORY_FLAGS, Mode::empty()).map_err(file_error)?;
        let stat = fs::fstat(&fd).map_err(file_error)?;
        let owner = rustix::process::geteuid().as_raw();
        let root_sticky = stat.st_uid == 0 && stat.st_mode & 0o1000 != 0;
        if !matches!(FileType::from_raw_mode(stat.st_mode), FileType::Directory)
            || (stat.st_uid != owner && stat.st_uid != 0)
            || (stat.st_mode & 0o022 != 0 && !root_sticky)
        {
            return Err(Error::Invalid);
        }
    }
    if path == Path::new("/") || !is_private(&fs::fstat(&fd).map_err(file_error)?) {
        return Err(Error::Invalid);
    }
    Ok(fd)
}

fn open_child(parent: &ProtectedDirectory, name: &OsStr) -> Result<OwnedFd> {
    component(name)?;
    let fd = fs::openat(parent, name, DIRECTORY_FLAGS, Mode::empty()).map_err(file_error)?;
    let stat = fs::fstat(&fd).map_err(file_error)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory || !is_private(&stat) {
        return Err(Error::Invalid);
    }
    Ok(fd)
}

fn is_private(stat: &Stat) -> bool {
    stat.st_uid == rustix::process::geteuid().as_raw() && stat.st_mode & 0o077 == 0
}

fn component(name: &OsStr) -> Result<()> {
    let name = name.as_bytes();
    if name.is_empty() || matches!(name, b"." | b"..") || name.contains(&b'/') {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn same_file(left: &impl AsFd, right: &impl AsFd) -> Result<bool> {
    let left = fs::fstat(left).map_err(file_error)?;
    let right = fs::fstat(right).map_err(file_error)?;
    Ok(left.st_dev == right.st_dev && left.st_ino == right.st_ino)
}

fn file_error(error: Errno) -> Error {
    match error {
        Errno::NOENT => Error::Missing,
        Errno::LOOP | Errno::NOTDIR => Error::Invalid,
        _ => Error::Unavailable,
    }
}
