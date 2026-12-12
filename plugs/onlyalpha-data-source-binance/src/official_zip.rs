//! Bounded reader for Binance's single-member, deflated public K-line ZIP.

use std::io::Read;

use flate2::{Crc, read::DeflateDecoder};

use crate::wire::{Error, Result};

const END_HEADER: usize = 22;
const CENTRAL_HEADER: usize = 46;
const LOCAL_HEADER: usize = 30;

pub(super) fn csv_member(archive: &[u8], member: &[u8], limit: usize) -> Result<Vec<u8>> {
    let end_offset = archive.len().checked_sub(END_HEADER).ok_or(Error::Shape)?;
    let end = &archive[end_offset..];
    if &end[..4] != b"PK\x05\x06" || end[4..12] != [0, 0, 0, 0, 1, 0, 1, 0] || u16_at(end, 20) != 0
    {
        return Err(Error::Shape);
    }
    let central_offset = u32_at(end, 16) as usize;
    let central = archive
        .get(central_offset..end_offset)
        .ok_or(Error::Shape)?;
    if central.len() != u32_at(end, 12) as usize
        || central.len() != CENTRAL_HEADER + member.len()
        || &central[..4] != b"PK\x01\x02"
        || u16_at(central, 8) != 0
        || u16_at(central, 10) != 8
        || usize::from(u16_at(central, 28)) != member.len()
        || central[30..36] != [0; 6]
        || u32_at(central, 42) != 0
        || &central[CENTRAL_HEADER..] != member
    {
        return Err(Error::Shape);
    }

    let start = LOCAL_HEADER + member.len();
    let local = archive
        .get(..central_offset)
        .filter(|bytes| bytes.len() > start)
        .ok_or(Error::Shape)?;
    if &local[..4] != b"PK\x03\x04"
        || local[6..26] != central[8..28]
        || usize::from(u16_at(local, 26)) != member.len()
        || u16_at(local, 28) != 0
        || &local[LOCAL_HEADER..start] != member
        || local.len() - start != u32_at(local, 18) as usize
    {
        return Err(Error::Shape);
    }

    let size = u32_at(local, 22) as usize;
    if size == 0 || size > limit {
        return Err(Error::TooLarge);
    }
    let deflated = &local[start..];
    let mut decoder = DeflateDecoder::new(deflated);
    let mut csv = Vec::with_capacity(size);
    (&mut decoder)
        .take((size + 1) as u64)
        .read_to_end(&mut csv)
        .map_err(|_| Error::Evidence)?;
    let mut crc = Crc::new();
    crc.update(&csv);
    if csv.len() != size
        || decoder.total_in() != deflated.len() as u64
        || crc.sum() != u32_at(local, 14)
    {
        return Err(Error::Evidence);
    }
    Ok(csv)
}

fn u16_at(header: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([header[offset], header[offset + 1]])
}

fn u32_at(header: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        header[offset],
        header[offset + 1],
        header[offset + 2],
        header[offset + 3],
    ])
}
