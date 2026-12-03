//! 在调用方提供的私有根目录中发布与验证不可变 Spot 原始证据及语义资源。
use crate::reference_capture::{
    REFERENCE_FILE_LIMIT, ReferenceCapture, encode_record, read_json, rows, text,
};
use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_json::{Value, json};
use onlyalpha_market_crypto::reference::{Kind, Reference, Result, raw_sha256};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const RAW: [&str; 2] = ["exchangeInfo.json", "executionRules.json"];
const MAX: u64 = REFERENCE_FILE_LIMIT as u64;
static STAGE: AtomicU64 = AtomicU64::new(0);
fn digest(id: &str) -> Result<()> {
    if id.len() == 64
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        Ok(())
    } else {
        Err("BINANCE_REFERENCE_DIGEST")
    }
}
fn directory(p: &Path) -> Result<()> {
    let m = fs::symlink_metadata(p).map_err(|_| "BINANCE_REFERENCE_DIRECTORY_UNAVAILABLE")?;
    if !m.file_type().is_dir() {
        return Err("BINANCE_REFERENCE_DIRECTORY_INVALID");
    }
    Ok(())
}
fn make_dir(p: &Path) -> Result<()> {
    match fs::create_dir(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => directory(p),
        Err(_) => Err("BINANCE_REFERENCE_DIRECTORY_UNAVAILABLE"),
    }
}
fn path(root: &Path, kind: &str, id: &str) -> Result<PathBuf> {
    digest(id)?;
    directory(root)?;
    let parent = root.join(kind);
    directory(&parent)?;
    let target = parent.join(id);
    directory(&target)?;
    Ok(target)
}
fn read(p: &Path) -> Result<Vec<u8>> {
    let m = fs::symlink_metadata(p).map_err(|_| "BINANCE_REFERENCE_FILE_UNAVAILABLE")?;
    if !m.file_type().is_file() || m.len() > MAX {
        return Err("BINANCE_REFERENCE_FILE_INVALID");
    }
    let mut bytes = Vec::new();
    fs::File::open(p)
        .map_err(|_| "BINANCE_REFERENCE_FILE_UNAVAILABLE")?
        .take(MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "BINANCE_REFERENCE_FILE_UNAVAILABLE")?;
    if bytes.len() as u64 > MAX {
        return Err("BINANCE_REFERENCE_FILE_INVALID");
    }
    Ok(bytes)
}
fn read_canonical(bytes: &[u8]) -> Result<Value> {
    let value = read_json(bytes)?;
    if encode_record(&value)? != bytes {
        return Err("BINANCE_REFERENCE_DOCUMENT_ENCODING");
    }
    Ok(value)
}
fn sync_dir(path: &Path) -> Result<()> {
    fs::File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| "BINANCE_REFERENCE_DIRECTORY_SYNC")
}
fn publish(
    root: &Path,
    kind: &str,
    id: &str,
    files: &[(&str, &[u8])],
    allow_create: bool,
    sync: &mut impl FnMut(&Path) -> Result<()>,
) -> Result<bool> {
    digest(id)?;
    if files
        .iter()
        .any(|(_, bytes)| bytes.len() > REFERENCE_FILE_LIMIT)
    {
        return Err("BINANCE_REFERENCE_JSON_LIMIT");
    }
    directory(root)?;
    let parent = root.join(kind);
    make_dir(&parent)?;
    sync(root)?;
    let target = parent.join(id);
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_dir() => {
            sync(&parent)?;
            return Ok(false);
        }
        Ok(_) => return Err("BINANCE_REFERENCE_TARGET_CONFLICT"),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err("BINANCE_REFERENCE_DIRECTORY_UNAVAILABLE"),
    }
    if !allow_create {
        return Err("BINANCE_REFERENCE_MANIFEST_MISMATCH");
    }
    let stage = loop {
        let n = STAGE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_add(1))
            .map_err(|_| "BINANCE_REFERENCE_STAGE_EXHAUSTED")?;
        let stage = parent.join(format!(".{id}.{n}"));
        match fs::create_dir(&stage) {
            Ok(()) => break stage,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return Err("BINANCE_REFERENCE_STAGE_UNAVAILABLE"),
        }
    };
    let mut stage_moved = false;
    let result = (|| {
        for (name, bytes) in files {
            let mut f =
                fs::File::create_new(stage.join(name)).map_err(|_| "BINANCE_REFERENCE_CREATE")?;
            f.write_all(bytes)
                .and_then(|_| f.sync_all())
                .map_err(|_| "BINANCE_REFERENCE_WRITE")?;
        }
        sync(&stage)?;
        let created = match fs::rename(&stage, &target) {
            Ok(()) => {
                stage_moved = true;
                true
            }
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::AlreadyExists | ErrorKind::DirectoryNotEmpty
                ) =>
            {
                false
            }
            Err(_) => return Err("BINANCE_REFERENCE_PUBLISH"),
        };
        sync(&parent)?;
        Ok(created)
    })();
    if !stage_moved && stage.exists() {
        for (name, _) in files {
            match fs::remove_file(stage.join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(_) => return Err("BINANCE_REFERENCE_STAGE_CLEANUP"),
            }
        }
        fs::remove_dir(&stage).map_err(|_| "BINANCE_REFERENCE_STAGE_CLEANUP")?;
    }
    result
}
pub fn load_spot_capture(root: &Path, expected: &str) -> Result<ReferenceCapture> {
    let target = path(root, "captures", expected)?;
    let bytes = read(&target.join("manifest.json"))?;
    let manifest = read_json(&bytes)?;
    let p = &manifest["provenance"];
    let at: OnlyUtcDateTime = text(&p["captured_at_utc"])?
        .parse()
        .map_err(|_| "BINANCE_REFERENCE_TIME")?;
    let requested = rows(&p["requested_symbols"])?
        .iter()
        .map(text)
        .collect::<Result<Vec<_>>>()?;
    let a = read(&target.join(RAW[0]))?;
    let b = read(&target.join(RAW[1]))?;
    let capture = ReferenceCapture::spot(&a, &b, at, text(&p["environment"])?, &requested)?;
    if capture.fingerprint() != expected || encode_record(capture.manifest())? != bytes {
        return Err("BINANCE_CAPTURE_MISMATCH");
    }
    Ok(capture)
}
fn reference_manifest(id: &str, observed_at: &Value, semantic_sha256: &str) -> Value {
    json!({"schema_version":2,"authority_fingerprint":id,"observed_at":observed_at,"semantic_sha256":semantic_sha256})
}

/// 读取调用方以可信发布清单摘要绑定的 Spot 语义资源。
pub fn load_spot_reference(root: &Path, id: &str, manifest_sha256: &str) -> Result<Reference> {
    digest(manifest_sha256)?;
    let target = path(root, "references", id)?;
    let bytes = read(&target.join("manifest.json"))?;
    if raw_sha256(&bytes) != manifest_sha256 {
        return Err("BINANCE_REFERENCE_MANIFEST_MISMATCH");
    }
    let manifest = read_canonical(&bytes)?;
    let semantic = read(&target.join("reference.json"))?;
    if manifest != reference_manifest(id, &manifest["observed_at"], &raw_sha256(&semantic)) {
        return Err("BINANCE_REFERENCE_MANIFEST_MISMATCH");
    }
    let r = Reference::load(
        &json!({"observed_at":manifest["observed_at"],"authority":read_canonical(&semantic)?}),
    )?;
    if r.fingerprint() != id {
        return Err("BINANCE_REFERENCE_IDENTITY");
    }
    Ok(r)
}
fn spot_authority(c: &ReferenceCapture) -> Result<&Reference> {
    let [r] = c.authorities() else {
        return Err("BINANCE_SPOT_CAPTURE_REQUIRED");
    };
    if r.kind() != Kind::Spot {
        return Err("BINANCE_SPOT_CAPTURE_REQUIRED");
    }
    Ok(r)
}
fn reference_documents(r: &Reference) -> Result<(Vec<u8>, Vec<u8>)> {
    let semantic = encode_record(&r.payload()["authority"])?;
    let manifest = encode_record(&reference_manifest(
        r.fingerprint(),
        &r.payload()["observed_at"],
        &raw_sha256(&semantic),
    ))?;
    Ok((semantic, manifest))
}

/// 在首次发布前计算拟写入的清单摘要。调用方可独立保存摘要和首次捕获以便恢复。
pub fn spot_reference_manifest_sha256(c: &ReferenceCapture) -> Result<String> {
    let (_, manifest) = reference_documents(spot_authority(c)?)?;
    Ok(raw_sha256(&manifest))
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpotPublication {
    pub capture_created: bool,
    pub reference_created: bool,
    pub reference_manifest_sha256: String,
}

/// 首次发布可省略清单摘要。复用已有语义资源需要调用方保存的可信清单摘要。
pub fn publish_spot(
    root: &Path,
    c: &ReferenceCapture,
    expected_reference_manifest_sha256: Option<&str>,
) -> Result<SpotPublication> {
    publish_spot_with_sync(root, c, expected_reference_manifest_sha256, &mut sync_dir)
}

fn publish_spot_with_sync(
    root: &Path,
    c: &ReferenceCapture,
    expected_reference_manifest_sha256: Option<&str>,
    sync: &mut impl FnMut(&Path) -> Result<()>,
) -> Result<SpotPublication> {
    if let Some(pin) = expected_reference_manifest_sha256 {
        digest(pin)?;
    }
    let r = spot_authority(c)?;
    let capture_manifest = encode_record(c.manifest())?;
    let (semantic, reference_manifest) = reference_documents(r)?;
    let candidate_sha256 = raw_sha256(&reference_manifest);
    let pin = expected_reference_manifest_sha256.unwrap_or(&candidate_sha256);

    let capture_created = publish(
        root,
        "captures",
        c.fingerprint(),
        &[
            (RAW[0], &c.evidence[0]),
            (RAW[1], &c.evidence[1]),
            ("manifest.json", &capture_manifest),
        ],
        true,
        sync,
    )?;
    if load_spot_capture(root, c.fingerprint())?.raw_evidence() != c.raw_evidence() {
        return Err("BINANCE_CAPTURE_RAW_CONFLICT");
    }
    let reference_created = publish(
        root,
        "references",
        r.fingerprint(),
        &[
            ("reference.json", &semantic),
            ("manifest.json", &reference_manifest),
        ],
        pin == candidate_sha256,
        sync,
    )?;
    if !reference_created && expected_reference_manifest_sha256.is_none() {
        return Err("BINANCE_REFERENCE_MANIFEST_PIN_REQUIRED");
    }
    if load_spot_reference(root, r.fingerprint(), pin)?.payload()["authority"]
        != r.payload()["authority"]
    {
        return Err("BINANCE_REFERENCE_CONFLICT");
    }
    Ok(SpotPublication {
        capture_created,
        reference_created,
        reference_manifest_sha256: pin.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_syncs_the_parent_without_cleaning_a_reused_stage_after_rename() {
        let root =
            std::env::temp_dir().join(format!("onlyalpha-reference-sync-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let capture = ReferenceCapture::spot(
            include_bytes!("../tests/fixtures/spot-exchange.json"),
            include_bytes!("../tests/fixtures/spot-execution.json"),
            "2026-09-01T08:00:01Z".parse().unwrap(),
            "LIVE",
            &["BTCUSDT", "ETHUSDT"],
        )
        .unwrap();
        let pin = spot_reference_manifest_sha256(&capture).unwrap();
        let parent = root.join("references");
        let id = capture.authorities()[0].fingerprint();
        let target = parent.join(id);
        let mut reference_stage = None;
        let failed = publish_spot_with_sync(&root, &capture, Some(&pin), &mut |path| {
            if path.parent() == Some(parent.as_path()) {
                reference_stage = Some(path.to_path_buf());
            }
            if path == parent.as_path() && target.is_dir() {
                // 另一个已通过目标检查的发布者可取得 rename 释放的暂存路径。
                let stage = reference_stage.as_ref().unwrap();
                fs::create_dir(stage).unwrap();
                fs::write(stage.join("manifest.json"), b"concurrent publisher").unwrap();
                return Err("BINANCE_REFERENCE_DIRECTORY_SYNC");
            }
            sync_dir(path)
        });
        assert_eq!(failed.unwrap_err(), "BINANCE_REFERENCE_DIRECTORY_SYNC");
        assert!(target.join("manifest.json").is_file());
        assert_eq!(
            fs::read(reference_stage.unwrap().join("manifest.json")).unwrap(),
            b"concurrent publisher",
        );
        let mut parent_synced = false;
        let retried = publish_spot_with_sync(&root, &capture, Some(&pin), &mut |path| {
            sync_dir(path)?;
            if path == parent.as_path() {
                parent_synced = true;
            }
            Ok(())
        })
        .unwrap();
        assert!(parent_synced);
        assert!(!retried.capture_created && !retried.reference_created);
        assert_eq!(retried.reference_manifest_sha256, pin);
        assert_eq!(
            load_spot_reference(&root, id, &pin).unwrap().fingerprint(),
            id
        );
        fs::remove_dir_all(root).unwrap();
    }
}
