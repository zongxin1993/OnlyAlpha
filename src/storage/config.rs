//! 业务进程显式选择的数据库配置。独立读者不打开包含其他登录的文件。

use super::{PreflightError, identifier, protected_files::read_bounded};
use rustix::fs::{self, Mode, OFlags, Stat};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::File,
    path::{Component, Path},
};

const ENV_FILE: &str = "ONLYALPHA_ENV_FILE";
const INVALID: PreflightError = PreflightError::InvalidSetting(ENV_FILE);
const LIMIT: usize = 1 << 20;
const KEYS: &[&str] = &[
    "ONLYALPHA_POSTGRES_DSN",
    "ONLYALPHA_POSTGRES_BUILDER_DSN",
    "ONLYALPHA_POSTGRES_READER_DSN",
    "ONLYALPHA_POSTGRES_DATABASE",
    "ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID",
    "ONLYALPHA_CLICKHOUSE_URL",
    "ONLYALPHA_CLICKHOUSE_DATABASE",
    "ONLYALPHA_CLICKHOUSE_USER",
    "ONLYALPHA_CLICKHOUSE_PASSWORD",
    "ONLYALPHA_CLICKHOUSE_ROLES",
    "ONLYALPHA_CLICKHOUSE_STORAGE_POLICY",
    "ONLYALPHA_CLICKHOUSE_POLICY_READER_USER",
    "ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD",
    "ONLYALPHA_CLICKHOUSE_INGEST_USER",
    "ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD",
];

pub(super) fn from_env() -> Result<impl Fn(&str) -> Option<String>, PreflightError> {
    crate::runtime_generation::require_business_view()
        .map_err(|_| PreflightError::PostgresPermissions)?;
    load(|key| std::env::var_os(key))
}

fn literal(value: OsString) -> Option<String> {
    value
        .into_string()
        .ok()
        .filter(|value| !value.contains(['\r', '\n', '\0']))
}

pub(super) fn environment_only(key: &str) -> Option<String> {
    std::env::var_os(key).and_then(literal)
}

fn load(
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<impl Fn(&str) -> Option<String>, PreflightError> {
    let mut values = BTreeMap::new();
    if let Some(path) = env(ENV_FILE) {
        let raw = read_private(Path::new(&path)).ok_or(INVALID)?;
        let text = std::str::from_utf8(&raw).map_err(|_| INVALID)?;
        if text.contains(['\r', '\0']) {
            return Err(INVALID);
        }
        for line in text.split('\n') {
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or(INVALID)?;
            if !identifier(key) {
                return Err(INVALID);
            }
            if KEYS.contains(&key) && values.insert(key.to_owned(), value.to_owned()).is_some() {
                return Err(INVALID);
            }
        }
    }
    Ok(move |key: &str| {
        if !KEYS.contains(&key) {
            return None;
        }
        match env(key) {
            Some(value) => literal(value),
            None => values.get(key).cloned(),
        }
    })
}

fn same_file(a: &Stat, b: &Stat) -> bool {
    a.st_dev == b.st_dev
        && a.st_ino == b.st_ino
        && a.st_mode == b.st_mode
        && a.st_uid == b.st_uid
        && a.st_nlink == b.st_nlink
        && a.st_size == b.st_size
        && a.st_mtime == b.st_mtime
        && a.st_mtime_nsec == b.st_mtime_nsec
        && a.st_ctime == b.st_ctime
        && a.st_ctime_nsec == b.st_ctime_nsec
}

/// 逐段打开，包含父目录在内均不跟随符号链接。读取前后复核原路径与句柄。
fn read_private(path: &Path) -> Option<Vec<u8>> {
    let path = std::path::absolute(path).ok()?;
    if path.file_name()? != ".env" {
        return None;
    }
    let before = fs::lstat(&path).ok()?;
    if fs::FileType::from_raw_mode(before.st_mode) != fs::FileType::RegularFile
        || before.st_uid != rustix::process::geteuid().as_raw()
        || !matches!(before.st_mode & 0o7777, 0o400 | 0o600)
        || before.st_nlink != 1
        || !(1..=LIMIT as i64).contains(&before.st_size)
    {
        return None;
    }
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let directory = flags | OFlags::DIRECTORY;
    let mut parent = fs::open("/", directory, Mode::empty()).ok()?;
    for part in path.parent()?.components().skip(1) {
        let Component::Normal(name) = part else {
            return None;
        };
        parent = fs::openat(&parent, name, directory, Mode::empty()).ok()?;
    }
    let mut file =
        File::from(fs::openat(&parent, ".env", flags | OFlags::NONBLOCK, Mode::empty()).ok()?);
    if !same_file(&before, &fs::fstat(&file).ok()?) {
        return None;
    }
    let bytes = read_bounded(&mut file, LIMIT).ok()?;
    (same_file(&before, &fs::fstat(&file).ok()?)
        && same_file(&before, &fs::lstat(&path).ok()?)
        && path.canonicalize().ok()? == path)
        .then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        fs::{self, DirBuilder, OpenOptions, Permissions},
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink},
        path::PathBuf,
    };

    struct Fixture(PathBuf);

    impl Fixture {
        fn new(content: &[u8]) -> Self {
            let mut random = [0; 16];
            getrandom::fill(&mut random).unwrap();
            let dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "onlyalpha-config-{:032x}",
                u128::from_ne_bytes(random)
            ));
            DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let path = dir.join(".env");
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap()
                .write_all(content)
                .unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(self.0.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn explicit_file_is_literal_and_environment_overrides_even_with_empty_values() {
        use std::os::unix::ffi::OsStringExt;
        const PG: &str = "ONLYALPHA_POSTGRES_DATABASE";
        const USER: &str = "ONLYALPHA_CLICKHOUSE_USER";
        const PASS: &str = "ONLYALPHA_CLICKHOUSE_PASSWORD";
        let file = Fixture::new(
            b"  # comment\n\nOTHER_KEY=x\nOTHER_KEY=y\nONLYALPHA_OPERATOR_SUBJECT_ID=ignored\n\
              ONLYALPHA_POSTGRES_DATABASE=filedb\nONLYALPHA_CLICKHOUSE_USER=reader\n\
              ONLYALPHA_CLICKHOUSE_PASSWORD=$HOME=\"$(cmd)\" # literal \n\
              ONLYALPHA_CLICKHOUSE_ROLES=\nONLYALPHA_CLICKHOUSE_INGEST_USER=ingest\n\
              ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD=insert-only",
        );
        let lookup = load(|key| match key {
            ENV_FILE => Some(file.0.clone().into_os_string()),
            PG => Some("envdb".into()),
            USER => Some(OsString::new()),
            _ => None,
        })
        .unwrap();
        assert_eq!(lookup(PG).as_deref(), Some("envdb"));
        assert_eq!(lookup(USER).as_deref(), Some(""));
        assert_eq!(lookup(PASS).as_deref(), Some("$HOME=\"$(cmd)\" # literal "));
        assert_eq!(lookup("ONLYALPHA_CLICKHOUSE_ROLES").as_deref(), Some(""));
        assert_eq!(
            lookup("ONLYALPHA_CLICKHOUSE_INGEST_USER").as_deref(),
            Some("ingest")
        );
        assert_eq!(
            lookup("ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD").as_deref(),
            Some("insert-only")
        );
        assert_eq!(lookup("OTHER_KEY"), None);
        assert_eq!(lookup("ONLYALPHA_OPERATOR_SUBJECT_ID"), None);
        let env_only = load(|key| (key == PG).then(|| "process".into())).unwrap();
        assert_eq!(env_only(PG).as_deref(), Some("process"));
        assert_eq!(env_only(PASS), None);
        for invalid in [
            OsString::from_vec(vec![0xff]),
            "bad\nvalue".into(),
            "bad\rvalue".into(),
        ] {
            let lookup = load(|key| match key {
                ENV_FILE => Some(file.0.clone().into_os_string()),
                PASS => Some(invalid.clone()),
                _ => None,
            })
            .unwrap();
            assert_eq!(lookup(PASS), None);
        }
    }

    #[test]
    fn database_settings_keep_the_same_endpoint_and_optional_ingest_snapshot() {
        let file = Fixture::new(
            b"ONLYALPHA_POSTGRES_DSN=node\n\
            ONLYALPHA_POSTGRES_BUILDER_DSN=builder\n\
            ONLYALPHA_POSTGRES_READER_DSN=reader\n\
            ONLYALPHA_POSTGRES_DATABASE=onlyalpha\n\
            ONLYALPHA_POSTGRES_SEMANTIC_STORE_ID=00000000-0000-4000-8000-000000000001\n\
            ONLYALPHA_CLICKHOUSE_URL=http://127.0.0.1:28133\n\
            ONLYALPHA_CLICKHOUSE_DATABASE=market\n\
            ONLYALPHA_CLICKHOUSE_USER=market_reader\n\
            ONLYALPHA_CLICKHOUSE_PASSWORD=read\n\
            ONLYALPHA_CLICKHOUSE_ROLES=\n\
            ONLYALPHA_CLICKHOUSE_STORAGE_POLICY=default\n\
            ONLYALPHA_CLICKHOUSE_POLICY_READER_USER=policy_reader\n\
            ONLYALPHA_CLICKHOUSE_POLICY_READER_PASSWORD=audit\n",
        );
        let input = |key: &str| (key == ENV_FILE).then(|| file.0.clone().into_os_string());
        let settings = super::super::Settings::read(load(input).unwrap()).unwrap();
        assert_eq!(settings.postgres.database, "onlyalpha");
        assert_eq!(settings.clickhouse.database, "market");
        assert!(settings.clickhouse.ingest.is_none());
        let lookup = load(|key| match key {
            "ONLYALPHA_CLICKHOUSE_INGEST_USER" => Some("ingest".into()),
            "ONLYALPHA_CLICKHOUSE_INGEST_PASSWORD" => Some("insert-only".into()),
            _ => input(key),
        })
        .unwrap();
        fs::write(&file.0, "ONLYALPHA_CLICKHOUSE_URL=https://other.invalid\n").unwrap();
        let settings = super::super::Settings::read(lookup).unwrap();
        assert_eq!(settings.clickhouse.url.host_str(), Some("127.0.0.1"));
        assert_eq!(
            settings.clickhouse.ingest,
            Some(("ingest".into(), "insert-only".into()))
        );
    }

    #[test]
    fn malformed_or_duplicate_database_fields_are_rejected_without_disclosure() {
        for content in [
            b"".as_slice(),
            b"unknown",
            b"export KEY=value",
            b"A=x\r\n",
            b"X=\0",
            b"X=\xff",
            b"1KEY=value",
            b"ONLYALPHA_POSTGRES_DSN=secret\nONLYALPHA_POSTGRES_DSN=other",
            b"ONLYALPHA_CLICKHOUSE_INGEST_USER=a\nONLYALPHA_CLICKHOUSE_INGEST_USER=b",
        ] {
            let file = Fixture::new(content);
            let error = load(|key| match key {
                ENV_FILE => Some(file.0.clone().into_os_string()),
                "ONLYALPHA_POSTGRES_DSN" => Some("override".into()),
                _ => None,
            })
            .err()
            .unwrap();
            assert_eq!(error, PreflightError::InvalidSetting(ENV_FILE));
            assert!(!error.to_string().contains("secret"));
        }
    }

    #[test]
    fn file_must_be_private_unaliased_bounded_and_explicitly_named() {
        let file = Fixture::new(b"ONLYALPHA_POSTGRES_DATABASE=onlyalpha\n");
        let path = &file.0;
        let dir = path.parent().unwrap();
        let accepted = |path: &std::path::Path| {
            load(|key| (key == ENV_FILE).then(|| path.as_os_str().to_owned())).is_ok()
        };
        assert!(accepted(path));
        fs::set_permissions(path, Permissions::from_mode(0o644)).unwrap();
        assert!(!accepted(path));
        fs::set_permissions(path, Permissions::from_mode(0o400)).unwrap();
        assert!(accepted(path));
        let other = dir.join("other");
        fs::hard_link(path, &other).unwrap();
        assert!(!accepted(path));
        fs::remove_file(path).unwrap();
        assert!(!accepted(path));
        assert!(!accepted(&other));
        symlink(&other, path).unwrap();
        assert!(!accepted(path));
        fs::remove_file(path).unwrap();
        fs::rename(&other, path).unwrap();
        let alias = dir.join("alias");
        symlink(dir, &alias).unwrap();
        assert!(!accepted(&alias.join(".env")));
        let oversized = Fixture::new(&vec![b' '; (1 << 20) + 1]);
        assert!(!accepted(&oversized.0));
    }
}
