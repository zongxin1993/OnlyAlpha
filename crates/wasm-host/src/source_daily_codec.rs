//! Immutable, bounded encoding of one confirmed daily batch.
use super::{
    ConfirmedDailyBatch, ConfirmedDailyObservation, DailyEvidenceBinding, DailyObservation,
    DailyQuery, Result, instant, sha256_hex, source_failure,
};
use serde::Serialize;
use std::{
    io::{self, Write},
    sync::Arc,
};

const MAGIC: &[u8] = b"OnlyAlpha.DailyBatch\0\x01";

fn invalid() -> crate::Error {
    source_failure("WASM_SOURCE_DAY_RECORD")
}

struct Writer {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::Error::other("daily record size limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Writer {
    fn field(&mut self, value: &[u8]) -> Result<()> {
        let size = u32::try_from(value.len()).map_err(|_| invalid())?;
        self.write_all(&size.to_be_bytes())
            .and_then(|_| self.write_all(value))
            .map_err(|_| invalid())
    }

    fn metadata(&mut self, value: &impl Serialize) -> Result<()> {
        let offset = self.bytes.len();
        self.write_all(&[0; 4]).map_err(|_| invalid())?;
        serde_json::to_writer(&mut *self, value).map_err(|_| invalid())?;
        let length = u32::try_from(self.bytes.len() - offset - 4).map_err(|_| invalid())?;
        self.bytes[offset..offset + 4].copy_from_slice(&length.to_be_bytes());
        Ok(())
    }
}

fn field<'a>(input: &mut &'a [u8]) -> Result<&'a [u8]> {
    let size = u32::from_be_bytes(
        input
            .split_off(..4)
            .ok_or_else(invalid)?
            .try_into()
            .map_err(|_| invalid())?,
    ) as usize;
    input.split_off(..size).ok_or_else(invalid)
}

fn check_row(
    row: &DailyObservation,
    binding: &DailyEvidenceBinding,
    total: &mut usize,
) -> Result<()> {
    *total = total.checked_add(row.bytes.len()).ok_or_else(invalid)?;
    if *total > binding.io_budget.output_bytes
        || row.bytes.len() > binding.io_budget.response_bytes
        || row.original_sha256 != sha256_hex(&row.bytes)
        || instant(&row.producer_started)? > instant(&row.received_at)?
    {
        return Err(invalid());
    }
    Ok(())
}

impl ConfirmedDailyBatch {
    /// The evidence owner commits these bytes and their digest together with the original batch receipt.
    pub fn encode(&self, max_bytes: usize) -> Result<Vec<u8>> {
        if self.observations.is_empty()
            || self.observations.len() > self.binding.io_budget.requests as usize
        {
            return Err(invalid());
        }
        let mut out = Writer {
            bytes: Vec::new(),
            limit: max_bytes,
        };
        out.write_all(MAGIC).map_err(|_| invalid())?;
        out.metadata(self.binding.as_ref())?;
        let count = u32::try_from(self.observations.len()).map_err(|_| invalid())?;
        out.write_all(&count.to_be_bytes()).map_err(|_| invalid())?;
        let mut total = 0;
        for row in &self.observations {
            if row.binding != self.binding {
                return Err(invalid());
            }
            let obs = &row.observation;
            check_row(obs, &self.binding, &mut total)?;
            out.metadata(&(
                &obs.query.api,
                &obs.query.parameters,
                &obs.query.fields,
                &obs.producer_started,
                &obs.received_at,
                &obs.original_sha256,
            ))?;
            out.field(&obs.bytes)?;
        }
        Ok(out.bytes)
    }

    /// Compare persisted identity with the independently obtained original binding, before reading rows.
    /// The caller verifies the externally committed content digest before invoking this method.
    pub fn decode(bytes: &[u8], expected: &DailyEvidenceBinding, max_bytes: usize) -> Result<Self> {
        if bytes.len() > max_bytes {
            return Err(invalid());
        }
        let mut input = bytes.strip_prefix(MAGIC).ok_or_else(invalid)?;
        let identity = field(&mut input)?;
        let mut current = Writer {
            bytes: Vec::new(),
            limit: identity.len(),
        };
        serde_json::to_writer(&mut current, expected).map_err(|_| invalid())?;
        if current.bytes != identity {
            return Err(invalid());
        }
        let count = u32::from_be_bytes(
            input
                .split_off(..4)
                .ok_or_else(invalid)?
                .try_into()
                .map_err(|_| invalid())?,
        );
        if count == 0 || count > expected.io_budget.requests {
            return Err(invalid());
        }
        let binding = Arc::new(expected.clone());
        let mut observations = Vec::new();
        let mut total = 0;
        for _ in 0..count {
            let (api, parameters, fields, producer_started, received_at, original_sha256) =
                serde_json::from_slice(field(&mut input)?).map_err(|_| invalid())?;
            let original = field(&mut input)?;
            if original.len() > expected.io_budget.response_bytes
                || original.len() > expected.io_budget.output_bytes.saturating_sub(total)
            {
                return Err(invalid());
            }
            let observation = DailyObservation {
                query: DailyQuery {
                    api,
                    parameters,
                    fields,
                },
                producer_started,
                received_at,
                original_sha256,
                bytes: original.to_vec(),
            };
            check_row(&observation, expected, &mut total)?;
            observations.push(ConfirmedDailyObservation {
                binding: Arc::clone(&binding),
                observation,
            });
        }
        if !input.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            binding,
            observations,
        })
    }
}
