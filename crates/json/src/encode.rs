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
                // 规范顺序的原件直接借用，避免为每条估值命令的每个嵌套对象重建索引。
                // 依赖启用 preserve_order 时仍逐层确认键序，无序对象继续显式排序。
                if fields.keys().is_sorted() {
                    let mut output = serializer.serialize_map(None)?;
                    for (key, value) in fields {
                        if Some(key.as_str()) != self.excluded_root_member {
                            output.serialize_entry(key, &Ordered::new(value))?;
                        }
                    }
                    return output.end();
                }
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

fn write<W: Write>(
    value: impl Serialize,
    writer: W,
    limit: usize,
) -> Result<Bounded<W>, JsonError> {
    write_bounded(writer, limit, |output| {
        serde_json::to_writer(output, &value).map_err(|_| JsonError::Unavailable)
    })
}

fn write_bounded<W: Write>(
    writer: W,
    limit: usize,
    serialize: impl FnOnce(&mut Bounded<W>) -> Result<(), JsonError>,
) -> Result<Bounded<W>, JsonError> {
    let mut output = Bounded {
        writer,
        count: 0,
        limit,
        exceeded: false,
    };
    if let Err(error) = serialize(&mut output) {
        return Err(if output.exceeded {
            JsonError::ResourceLimit
        } else {
            error
        });
    }
    Ok(output)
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
    encode_ordered_at(value, 0, limits).map(|(bytes, _)| bytes)
}

fn encode_ordered_at(
    value: Ordered<'_>,
    depth: usize,
    limits: &JsonLimits,
) -> Result<(Vec<u8>, usize), JsonError> {
    let nodes =
        crate::parse::check_value_at(value.value, depth, limits, value.excluded_root_member)?;
    let output = write(value, Vec::new(), limits.max_output_bytes)?;
    Ok((output.writer, nodes))
}

/// 按完整记录中的实际深度（根为 0）校验并编码，返回片段字节和含自身的节点数。
pub fn encode_record_at(
    value: &Value,
    depth: usize,
    limits: &JsonLimits,
) -> Result<(Vec<u8>, usize), JsonError> {
    crate::record::validate_record_at(value, depth)?;
    encode_ordered_at(Ordered::new(value), depth, limits)
}

/// 按记录规则直接编码严格升序的借用字符串映射。对象和各值计入节点数，键不计节点。
pub fn encode_string_map_at<'a>(
    entries: impl Iterator<Item = (&'a String, &'a String)>,
    depth: usize,
    limits: &JsonLimits,
) -> Result<(Vec<u8>, usize), JsonError> {
    if depth >= crate::record::MAX_RECORD_CONTAINERS {
        return Err(JsonError::ResourceLimit);
    }
    let mut nodes = 0;
    crate::parse::count_node(depth, &mut nodes, limits)?;
    let output = write_bounded(Vec::new(), limits.max_output_bytes, |writer| {
        let mut serializer = serde_json::Serializer::new(writer);
        let mut map = serializer
            .serialize_map(None)
            .map_err(|_| JsonError::Unavailable)?;
        let mut previous: Option<&String> = None;
        for (key, value) in entries {
            match previous {
                None => crate::record::check_first_key(key)?,
                Some(last) if last == key => return Err(JsonError::DuplicateKey),
                Some(last) if last > key => return Err(JsonError::Syntax),
                Some(_) => {}
            }
            crate::parse::count_node(depth + 1, &mut nodes, limits)?;
            crate::parse::check_object_members(nodes - 1, limits)?;
            map.serialize_entry(key, value)
                .map_err(|_| JsonError::Unavailable)?;
            previous = Some(key);
        }
        SerializeMap::end(map).map_err(|_| JsonError::Unavailable)
    })?;
    Ok((output.writer, nodes))
}

/// Compact bytes of an owner-validated record. The workspace Value map
/// supplies its established sorted order. Use `encode` at bounded interfaces.
pub fn compact_bytes(record: &Value) -> Vec<u8> {
    // 已验证的内部记录无需在每个写入片段上重复计量 usize::MAX。
    serde_json::to_vec(record).expect("Value serialization into a byte buffer")
}

/// Encode an ordered array of borrowed, owner-validated records without cloning them.
pub fn compact_array(records: &[&Value]) -> Vec<u8> {
    write(records, Vec::new(), usize::MAX)
        .expect("Value array serialization into a byte buffer")
        .writer
}

/// Validate a persistence record and encode it within the owner's byte limit.
pub fn encode_record(record: &Value, max_bytes: usize) -> Result<Vec<u8>, JsonError> {
    let mut bytes = Vec::new();
    write_record(record, &mut bytes, max_bytes)?;
    Ok(bytes)
}

/// 按持久化记录的原编码写入有界流。失败时调用方须丢弃已经交付的前缀。
pub fn write_record<W: Write>(
    record: &Value,
    writer: W,
    max_bytes: usize,
) -> Result<usize, JsonError> {
    crate::validate_record(record)?;
    write(record, writer, max_bytes).map(|output| output.count)
}

/// Compact text for an owner-validated record, using the same bytes as `compact_bytes`.
pub fn compact_text(record: &Value) -> String {
    String::from_utf8(compact_bytes(record)).expect("JSON serialization is UTF-8")
}

/// Measure the compact encoding of a record without retaining the output.
pub fn compact_len(record: &Value) -> usize {
    measure(record, usize::MAX).expect("Value serialization into a byte counter")
}

/// 逐段比对已校验值的紧凑编码和原始字节，不分配整份输出。
pub fn compact_matches(record: &Value, raw: &[u8]) -> bool {
    struct Expected<'a>(&'a [u8]);
    impl Write for Expected<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .strip_prefix(bytes)
                .ok_or(io::ErrorKind::InvalidData)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    write(record, Expected(raw), raw.len()).is_ok_and(|out| out.writer.0.is_empty())
}

/// Measure a serializable value, stopping when the caller's byte budget is exhausted.
pub fn measure(value: &impl Serialize, max_bytes: usize) -> Result<usize, JsonError> {
    write(value, io::sink(), max_bytes).map(|output| output.count)
}

/// Compact identity bytes for an owner-validated object with one field omitted.
pub fn compact_without_root_member(record: &Value, member: &str) -> Result<Vec<u8>, JsonError> {
    if !record.is_object() {
        return Err(JsonError::Syntax);
    }
    let value = Ordered {
        value: record,
        excluded_root_member: Some(member),
    };
    write(value, Vec::new(), usize::MAX).map(|output| output.writer)
}
