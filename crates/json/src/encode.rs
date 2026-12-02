use crate::{JsonError, JsonLimits, Value};
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap, SerializeSeq},
};
use std::{
    collections::BTreeMap,
    io::{self, Write},
};

struct Ordered<'a> {
    value: &'a Value,
    excluded_root_member: Option<&'a str>,
}

impl<'a> Ordered<'a> {
    fn new(value: &'a Value) -> Self {
        Self {
            value,
            excluded_root_member: None,
        }
    }
}

impl Serialize for Ordered<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.value {
            Value::Object(fields) => {
                let sorted: BTreeMap<_, _> = fields
                    .iter()
                    .filter(|(key, _)| Some(key.as_str()) != self.excluded_root_member)
                    .collect();
                let mut output = serializer.serialize_map(Some(sorted.len()))?;
                for (key, value) in sorted {
                    output.serialize_entry(key, &Ordered::new(value))?;
                }
                output.end()
            }
            Value::Array(items) => {
                let mut output = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    output.serialize_element(&Ordered::new(item))?;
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

fn write<W: Write>(value: Ordered<'_>, writer: W, limit: usize) -> Result<W, JsonError> {
    let mut output = Bounded {
        writer,
        count: 0,
        limit,
        exceeded: false,
    };
    if serde_json::to_writer(&mut output, &value).is_err() {
        return Err(if output.exceeded {
            JsonError::ResourceLimit
        } else {
            JsonError::Unavailable
        });
    }
    Ok(output.writer)
}

pub(crate) fn check_input_size(value: &Value, limit: usize) -> Result<(), JsonError> {
    write(Ordered::new(value), io::sink(), limit).map(|_| ())
}

/// 核对现有值能否在结构和紧凑输出限额内编码，无须保留输出缓冲。
pub fn check_encoding_limits(value: &Value, limits: &JsonLimits) -> Result<(), JsonError> {
    crate::parse::check_value(value, limits, None)?;
    check_input_size(value, limits.max_output_bytes)
}

pub fn encode(value: &Value, limits: &JsonLimits) -> Result<Vec<u8>, JsonError> {
    encode_ordered(Ordered::new(value), limits)
}

/// 编码对象时略过指定的顶层成员。限额只计算实际编码的内容。
pub fn encode_without_root_member(
    value: &Value,
    member: &str,
    limits: &JsonLimits,
) -> Result<Vec<u8>, JsonError> {
    if !value.is_object() {
        return Err(JsonError::Syntax);
    }
    encode_ordered(
        Ordered {
            value,
            excluded_root_member: Some(member),
        },
        limits,
    )
}

fn encode_ordered(value: Ordered<'_>, limits: &JsonLimits) -> Result<Vec<u8>, JsonError> {
    crate::parse::check_value(value.value, limits, value.excluded_root_member)?;
    write(value, Vec::new(), limits.max_output_bytes)
}
