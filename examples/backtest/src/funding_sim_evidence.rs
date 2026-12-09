//! Frozen original evidence for the single USD-M funding simulation.

use onlyalpha_data_source_binance::usdm_funding_replay::decode_tardis_response;
use onlyalpha_domain::time::OnlyUtcDateTime;
use onlyalpha_wasm_host::sha256_hex;
use serde_json::{Value, json};
use std::{
    error::Error,
    fs::File,
    io::{Read, Seek},
    path::Path,
    process::{Command, Stdio},
};

const MANIFEST: &[u8] =
    include_bytes!("../../../test-data/crypto-backtest/usdm-funding-sim-sources.json");
const FILE_LIMIT: u64 = 16 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

pub(super) struct VerifiedArchive {
    pub(super) csv: Vec<u8>,
    pub(super) sha256: String,
}

pub(super) struct VerifiedInputs {
    pub(super) spot: VerifiedArchive,
    pub(super) contract: VerifiedArchive,
    pub(super) mark: VerifiedArchive,
    pub(super) index: VerifiedArchive,
    pub(super) tardis_ndjson: String,
    pub(super) manifest_sha256: String,
    pub(super) provenance: Value,
}

pub(super) fn verify(directory: &Path) -> Result<VerifiedInputs> {
    let manifest: Value = serde_json::from_slice(MANIFEST)?;
    if manifest["version"] != 1
        || manifest["utc_day"] != "2026-12-01"
        || manifest["spot_instrument"] != "BTCUSDT.BINANCE"
        || manifest["perpetual_instrument"] != "BTCUSDT-PERP.BINANCE"
        || manifest["interval"] != "1m"
    {
        return Err("funding evidence: unexpected frozen manifest identity".into());
    }

    let (spot, spot_receipts) = archive(directory, &manifest, "spot")?;
    let (contract, contract_receipts) = archive(directory, &manifest, "contract")?;
    let (mark, mark_receipts) = archive(directory, &manifest, "mark")?;
    let (index, index_receipts) = archive(directory, &manifest, "index")?;

    let tardis = &manifest["tardis"];
    let target_directory = directory.join("tardis-target");
    let capture = capture(
        &target_directory,
        "tardis-feed",
        text(tardis, "uri")?,
        text(tardis, "gzip_sha256")?,
        text(tardis, "receipt_sha256")?,
        "gzip",
    )?;
    let tardis_ndjson = decode_tardis_response(&capture.body)?;
    let stored = read_file(&target_directory.join("decoded.ndjson"))?.1;
    check_decoded(tardis_ndjson.as_bytes(), &stored, tardis)?;
    verify_target_line(&tardis_ndjson, &tardis["target"])?;

    let rejections = verify_rejections(directory, &manifest, &mark, &index, &tardis_ndjson)?;
    let manifest_sha256 = sha256_hex(MANIFEST);
    let provenance = json!({
        "manifest_sha256": manifest_sha256,
        "frozen_sources": manifest,
        "receipts": {
            "spot": spot_receipts,
            "contract": contract_receipts,
            "mark": mark_receipts,
            "index": index_receipts,
            "tardis": capture.receipt
        },
        "evidence_rejections": rejections
    });
    Ok(VerifiedInputs {
        spot,
        contract,
        mark,
        index,
        tardis_ndjson,
        manifest_sha256,
        provenance,
    })
}

fn archive(directory: &Path, manifest: &Value, role: &str) -> Result<(VerifiedArchive, Value)> {
    let expected = &manifest["archives"][role];
    let uri = text(expected, "zip_uri")?;
    let zip_name = text(manifest, "zip_file")?;
    let csv_member = text(manifest, "csv_member")?;
    let zip_sha256 = text(expected, "zip_sha256")?;
    let csv_sha256 = text(expected, "csv_sha256")?;
    let directory = directory.join(role);
    let check = capture(
        &directory,
        "official-checksum",
        &format!("{uri}.CHECKSUM"),
        text(expected, "checksum_sha256")?,
        text(expected, "checksum_receipt_sha256")?,
        "identity",
    )?;
    verify_checksum(&check.body, zip_sha256, zip_name)?;

    let mut zip = capture(
        &directory,
        "official-zip",
        uri,
        zip_sha256,
        text(expected, "zip_receipt_sha256")?,
        "identity",
    )?;
    let members = unzip(&mut zip.file, &["-Z1", "/dev/fd/0"])?;
    verify_members(&members, csv_member)?;
    let extracted = unzip(&mut zip.file, &["-p", "/dev/fd/0", csv_member])?;
    verify_digest(&extracted, csv_sha256, "ZIP CSV member")?;
    zip.file.rewind()?;
    if read_bounded(&mut zip.file)? != zip.body {
        return Err(format!("funding evidence: {role} ZIP changed during extraction").into());
    }
    let csv = read_file(&directory.join("original.csv"))?.1;
    verify_digest(&csv, csv_sha256, "retained CSV")?;
    if extracted != csv {
        return Err(format!("funding evidence: {role} retained CSV differs from ZIP").into());
    }
    Ok((
        VerifiedArchive {
            csv,
            sha256: csv_sha256.to_owned(),
        },
        json!({"checksum": check.receipt, "zip": zip.receipt}),
    ))
}

struct Capture {
    file: File,
    body: Vec<u8>,
    receipt: Value,
}

fn capture(
    directory: &Path,
    stem: &str,
    uri: &str,
    body_sha256: &str,
    receipt_sha256: &str,
    encoding: &str,
) -> Result<Capture> {
    let receipt_path = directory.join(format!("{stem}.capture.json"));
    let receipt_bytes = read_file(&receipt_path)?.1;
    verify_digest(&receipt_bytes, receipt_sha256, "HTTP capture receipt")?;
    let receipt: Value = serde_json::from_slice(&receipt_bytes)?;
    let body_file = format!("{stem}.body");
    let headers_file = format!("{stem}.headers");
    let requested: OnlyUtcDateTime = text(&receipt, "request_started_utc")?.parse()?;
    let received: OnlyUtcDateTime = text(&receipt, "receipt_completed_utc")?.parse()?;
    if receipt["uri"] != uri
        || receipt["http_status"] != "200"
        || receipt["curl_exit_code"] != 0
        || receipt["accept_encoding"] != encoding
        || receipt["content_encoding"] != encoding
        || receipt["body_file"] != body_file
        || receipt["headers_file"] != headers_file
        || requested > received
    {
        return Err(format!(
            "funding evidence: wrong HTTP capture identity at {}",
            receipt_path.display()
        )
        .into());
    }

    let (file, body) = read_file(&directory.join(&body_file))?;
    verify_digest(&body, body_sha256, "HTTP response body")?;
    if receipt["received_body_sha256"] != body_sha256
        || receipt["received_body_bytes"].as_u64() != Some(body.len() as u64)
    {
        return Err(format!(
            "funding evidence: HTTP body disagrees with {}",
            receipt_path.display()
        )
        .into());
    }

    let header_bytes = read_file(&directory.join(headers_file))?.1;
    verify_digest(
        &header_bytes,
        text(&receipt, "headers_sha256")?,
        "HTTP response headers",
    )?;
    verify_headers(&header_bytes, encoding)?;
    Ok(Capture {
        file,
        body,
        receipt,
    })
}

fn verify_headers(header_bytes: &[u8], encoding: &str) -> Result<()> {
    let mut lines = std::str::from_utf8(header_bytes)?.lines();
    let mut status = lines
        .next()
        .ok_or("funding evidence: missing HTTP status line")?
        .split_ascii_whitespace();
    if !status
        .next()
        .is_some_and(|protocol| protocol.starts_with("HTTP/"))
        || status.next() != Some("200")
    {
        return Err("funding evidence: non-200 original HTTP response".into());
    }
    let mut encodings = lines
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, value)| value.trim());
    if encodings.next().unwrap_or("identity") != encoding || encodings.next().is_some() {
        return Err("funding evidence: wrong original HTTP encoding".into());
    }
    Ok(())
}

fn check_decoded(decoded: &[u8], stored: &[u8], tardis: &Value) -> Result<()> {
    verify_digest(
        decoded,
        text(tardis, "ndjson_sha256")?,
        "decoded Tardis body",
    )?;
    if decoded != stored {
        return Err("funding evidence: retained NDJSON differs from decoded gzip".into());
    }
    Ok(())
}

fn verify_target_line(ndjson: &str, expected: &Value) -> Result<()> {
    let number = expected["line_zero_based"]
        .as_u64()
        .and_then(|number| usize::try_from(number).ok())
        .ok_or("funding evidence: invalid frozen Tardis line index")?;
    let raw = ndjson
        .lines()
        .nth(number)
        .ok_or("funding evidence: target line missing from the frozen Tardis response")?;
    verify_digest(
        raw.as_bytes(),
        text(expected, "line_sha256")?,
        "original Tardis line",
    )?;
    let (captured_at, envelope) = raw
        .split_once(' ')
        .ok_or("funding evidence: Tardis record lacks its capture timestamp")?;
    let envelope: Value = serde_json::from_str(envelope)?;
    if expected["tardis_captured_at"] != captured_at
        || envelope["stream"] != expected["stream"]
        || envelope["generated"] != expected["generated"]
        || envelope["data"] != expected["data"]
    {
        return Err("funding evidence: Tardis target fields differ from frozen expectation".into());
    }
    Ok(())
}

fn verify_checksum(bytes: &[u8], zip_sha256: &str, zip_name: &str) -> Result<()> {
    let mut fields = std::str::from_utf8(bytes)?.split_ascii_whitespace();
    if fields.next() != Some(zip_sha256)
        || fields.next() != Some(zip_name)
        || fields.next().is_some()
    {
        return Err("funding evidence: official CHECKSUM does not bind the expected ZIP".into());
    }
    Ok(())
}

fn verify_members(members: &[u8], csv_member: &str) -> Result<()> {
    let mut members = std::str::from_utf8(members)?.lines();
    if members.next() != Some(csv_member) || members.next().is_some() {
        return Err("funding evidence: ZIP must contain exactly the expected CSV member".into());
    }
    Ok(())
}

fn verify_digest(bytes: &[u8], expected: &str, label: &str) -> Result<()> {
    let actual = sha256_hex(bytes);
    if actual != expected {
        return Err(format!(
            "funding evidence: {label} SHA-256 mismatch, got {actual}, expected {expected}"
        )
        .into());
    }
    Ok(())
}

fn read_file(path: &Path) -> Result<(File, Vec<u8>)> {
    let metadata = path
        .symlink_metadata()
        .map_err(|error| format!("funding evidence: cannot read {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("funding evidence: {} is not a regular file", path.display()).into());
    }
    let mut file = File::open(path)
        .map_err(|error| format!("funding evidence: cannot open {}: {error}", path.display()))?;
    let bytes = read_bounded(&mut file)?;
    Ok((file, bytes))
}

fn read_bounded(file: &mut File) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err("funding evidence: original exceeds the offline replay size limit".into());
    }
    Ok(bytes)
}

fn unzip(file: &mut File, arguments: &[&str]) -> Result<Vec<u8>> {
    file.rewind()?;
    // Reuse the verified ZIP descriptor and exclude host unzip options.
    let output = Command::new("/usr/bin/unzip")
        .env_clear()
        .args(arguments)
        .stdin(Stdio::from(file.try_clone()?))
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "funding evidence: unzip failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(output.stdout)
}

fn text<'a>(object: &'a Value, field: &str) -> Result<&'a str> {
    object[field]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("funding evidence: missing frozen or captured {field}").into())
}

fn verify_rejections(
    directory: &Path,
    manifest: &Value,
    mark: &VerifiedArchive,
    index: &VerifiedArchive,
    ndjson: &str,
) -> Result<Vec<&'static str>> {
    let missing_path = directory
        .join("tardis-target")
        .join("decoded.ndjson")
        .join("missing");
    let mut wrong_role = manifest.clone();
    wrong_role["archives"]["mark"] = manifest["archives"]["index"].clone();
    let mark_metadata = &manifest["archives"]["mark"];
    let mark_zip = text(mark_metadata, "zip_sha256")?;
    let bad_checksum = format!("{mark_zip}  unexpected.zip");
    let csv_member = text(manifest, "csv_member")?;
    let duplicate_members = format!("{csv_member}\n{csv_member}\n");
    let mut wrong_target = manifest["tardis"]["target"].clone();
    wrong_target["data"]["markPrice"] = json!("60669.90000001");
    let probes = [
        (
            "missing_original",
            read_file(&missing_path).map(|_| ()),
            "cannot read",
        ),
        (
            "unreadable_original",
            read_file(directory).map(|_| ()),
            "not a regular file",
        ),
        (
            "wrong_archive_role",
            archive(directory, &wrong_role, "mark").map(|_| ()),
            "capture receipt SHA-256 mismatch",
        ),
        (
            "wrong_csv_sha256",
            verify_digest(&mark.csv, &index.sha256, "retained CSV"),
            "retained CSV SHA-256 mismatch",
        ),
        (
            "wrong_zip_sha256",
            capture(
                &directory.join("mark"),
                "official-zip",
                text(mark_metadata, "zip_uri")?,
                text(&manifest["archives"]["index"], "zip_sha256")?,
                text(mark_metadata, "zip_receipt_sha256")?,
                "identity",
            )
            .map(|_| ()),
            "HTTP response body SHA-256 mismatch",
        ),
        (
            "wrong_checksum_member",
            verify_checksum(
                bad_checksum.as_bytes(),
                mark_zip,
                text(manifest, "zip_file")?,
            ),
            "CHECKSUM does not bind",
        ),
        (
            "duplicate_zip_member",
            verify_members(duplicate_members.as_bytes(), csv_member),
            "exactly the expected CSV member",
        ),
        (
            "wrong_retained_ndjson",
            check_decoded(ndjson.as_bytes(), b"", &manifest["tardis"]),
            "retained NDJSON differs",
        ),
        (
            "missing_tardis_line",
            verify_target_line("", &manifest["tardis"]["target"]),
            "target line missing",
        ),
        (
            "wrong_frozen_mark",
            verify_target_line(ndjson, &wrong_target),
            "target fields differ",
        ),
    ];
    probes
        .into_iter()
        .map(|(name, result, reason)| match result {
            Err(error) if error.to_string().contains(reason) => Ok(name),
            outcome => {
                Err(format!("funding evidence rejection probe {name} returned {outcome:?}").into())
            }
        })
        .collect()
}
