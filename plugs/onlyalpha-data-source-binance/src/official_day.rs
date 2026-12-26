//! Binance 同名 BTCUSDT 1m 日档。来源角色由受权清单绑定，不能从 ZIP 文件名推断。

use crate::{
    official_zip::csv_member,
    reference_capture::original_sha256,
    wire::{Error, Result},
};
use onlyalpha_domain::time::OnlyTimestamp;

pub(crate) const DAY_MS: i64 = 86_400_000;
pub(crate) const MAX_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn basename(start_ms: i64) -> Result<String> {
    if start_ms < 0 || start_ms % DAY_MS != 0 {
        return Err(Error::Range);
    }
    let day = OnlyTimestamp::from_unix_millis(start_ms.into())
        .to_datetime_exact()
        .map_err(|_| Error::Range)?
        .to_string();
    let (date, _) = day.split_once('T').ok_or(Error::Range)?;
    Ok(format!("BTCUSDT-1m-{date}"))
}

pub(crate) fn verified_csv(
    name: &str,
    archive: &[u8],
    checksum: &[u8],
    archive_sha256: &str,
    checksum_sha256: &str,
    unix_metadata: bool,
) -> Result<Vec<u8>> {
    if archive.len() as u64 > MAX_BYTES || checksum.len() > 4096 {
        return Err(Error::TooLarge);
    }
    if original_sha256(archive) != archive_sha256 || original_sha256(checksum) != checksum_sha256 {
        return Err(Error::Evidence);
    }
    let zip = format!("{name}.zip");
    let mut fields = std::str::from_utf8(checksum)
        .map_err(|_| Error::Evidence)?
        .split_ascii_whitespace();
    if fields.next() != Some(archive_sha256)
        || fields.next() != Some(zip.as_str())
        || fields.next().is_some()
    {
        return Err(Error::Evidence);
    }
    let member = format!("{name}.csv");
    csv_member(
        archive,
        member.as_bytes(),
        MAX_BYTES as usize,
        unix_metadata,
    )
}
