use crate::{JsonError, JsonLimits, Value};
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap, SerializeSeq},
};
use std::{
    collections::BTreeMap,
    io::{self, Write},
};

struct Ordered<'a>(&'a Value);
impl Serialize for Ordered<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(fields) => {
                let sorted: BTreeMap<_, _> = fields.iter().collect();
                let mut output = serializer.serialize_map(Some(sorted.len()))?;
                for (key, value) in sorted {
                    output.serialize_entry(key, &Ordered(value))?;
                }
                output.end()
            }
            Value::Array(items) => {
                let mut output = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    output.serialize_element(&Ordered(item))?;
                }
                output.end()
            }
            scalar => scalar.serialize(serializer),
        }
    }
}

struct Bounded<W> {
    writer: W,
    count: usize,
    limit: usize,
    exceeded: bool,
}
impl<W: Write> Write for Bounded<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self
            .count
            .checked_add(bytes.len())
            .is_none_or(|n| n > self.limit)
        {
            self.exceeded = true;
            return Err(io::Error::other("JSON output limit"));
        }
        let written = self.writer.write(bytes)?;
        self.count += written;
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

fn write<W: Write>(value: &Value, writer: W, limit: usize) -> Result<W, JsonError> {
    let mut output = Bounded {
        writer,
        count: 0,
        limit,
        exceeded: false,
    };
    if serde_json::to_writer(&mut output, &Ordered(value)).is_err() {
        return Err(if output.exceeded {
            JsonError::ResourceLimit
        } else {
            JsonError::Unavailable
        });
    }
    Ok(output.writer)
}

pub(crate) fn check_input_size(value: &Value, limit: usize) -> Result<(), JsonError> {
    write(value, io::sink(), limit).map(|_| ())
}

pub fn encode(value: &Value, limits: &JsonLimits) -> Result<Vec<u8>, JsonError> {
    crate::parse::check_value(value, limits)?;
    write(value, Vec::new(), limits.max_output_bytes)
}
