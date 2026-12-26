use crate::{Document, JsonError, JsonLimits, Map, Number, Value};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::collections::BTreeMap;

// 外层先由 Serde 完整验证一个 JSON 值。只用流式读取器的字节偏移借用
// 原文字面量。普通文档允许同名保留键，不能把任意对象先解析成 RawValue。
fn take<'a, T: Deserialize<'a>>(rest: &mut &'a str) -> Result<(T, &'a str), JsonError> {
    let start = rest.trim_start();
    let mut stream = serde_json::Deserializer::from_str(start).into_iter::<T>();
    let value = stream
        .next()
        .ok_or(JsonError::Syntax)?
        .map_err(|_| JsonError::Syntax)?;
    let (raw, tail) = start.split_at(stream.byte_offset());
    *rest = tail.trim_start();
    Ok((value, raw))
}

// 仅用于已经完整验证的容器，分隔符与键、值各自的边界来自原文。
fn children(text: &str, open: char, close: char) -> Result<&str, JsonError> {
    text.trim()
        .strip_prefix(open)
        .and_then(|s| s.strip_suffix(close))
        .map(str::trim)
        .ok_or(JsonError::Syntax)
}

fn read_members<'a>(input: &'a str, limit: usize) -> Result<Vec<(String, &'a str)>, JsonError> {
    let mut rest = children(input, '{', '}')?;
    let mut fields: Vec<(String, &str)> = Vec::new();
    let mut sorted = None;
    let mut count = 0;
    while !rest.is_empty() {
        if count != 0 {
            rest = rest.strip_prefix(',').ok_or(JsonError::Syntax)?;
        }
        let (key, _) = take::<String>(&mut rest)?;
        rest = rest.strip_prefix(':').ok_or(JsonError::Syntax)?;
        // 规范记录的键已按序排列。首次逆序才建索引，遇到重复键立即拒绝。
        if fields.last().is_some_and(|(last, _)| key <= *last) {
            sorted = Some(BTreeMap::from_iter(std::mem::take(&mut fields)));
        }
        let read_value = |rest: &mut &'a str| {
            if count >= limit {
                return Err(JsonError::ResourceLimit);
            }
            take::<IgnoredAny>(rest).map(|(_, raw)| raw)
        };
        if let Some(map) = &mut sorted {
            let std::collections::btree_map::Entry::Vacant(entry) = map.entry(key) else {
                return Err(JsonError::DuplicateKey);
            };
            entry.insert(read_value(&mut rest)?);
        } else {
            fields.push((key, read_value(&mut rest)?));
        }
        count += 1;
    }
    Ok(sorted.map_or(fields, |map| map.into_iter().collect()))
}

impl Document {
    /// 返回对象直接成员的原始字面量，字段名按 JSON 转义解码。文档已通过严格解析。
    pub fn object_fields(&self) -> Result<BTreeMap<String, &str>, JsonError> {
        Ok(read_members(self.raw(), usize::MAX)?.into_iter().collect())
    }

    /// 显式请求 RawValue 时，成员还必须符合 Serde 的原始值约束。
    pub fn raw_object_fields(&self) -> Result<BTreeMap<String, &RawValue>, JsonError> {
        read_fields(self.raw())
    }
}

fn read_fields(input: &str) -> Result<BTreeMap<String, &RawValue>, JsonError> {
    read_members(input, usize::MAX)?
        .into_iter()
        .map(|(key, raw)| {
            let value = serde_json::from_str::<&RawValue>(raw).map_err(|_| JsonError::Syntax)?;
            Ok((key, value))
        })
        .collect()
}

/// 读取 RawValue 的直接对象成员，拒绝解码后的重复键。全树校验使用 parse。
pub fn raw_object_fields(input: &RawValue) -> Result<BTreeMap<String, &RawValue>, JsonError> {
    read_fields(input.get())
}

/// 仅校验紧凑对象的外层编码，按原文借用各值。调用方仍须验证子项和总字节预算。
pub fn record_fields(input: &str, limit: usize) -> Result<BTreeMap<String, &str>, JsonError> {
    struct Record<'a> {
        limit: usize,
        exceeded: &'a mut bool,
    }
    impl<'de> Visitor<'de> for Record<'_> {
        type Value = BTreeMap<String, &'de str>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("compact JSON object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut fields = BTreeMap::new();
            while let Some(key) = map.next_key::<String>()? {
                if fields.len() == self.limit {
                    *self.exceeded = true;
                    return Err(serde::de::Error::custom("too many keys"));
                }
                if fields
                    .last_key_value()
                    .is_some_and(|(last, _)| last >= &key)
                {
                    return Err(serde::de::Error::custom("unordered keys"));
                }
                fields.insert(key, map.next_value::<&RawValue>()?.get());
            }
            Ok(fields)
        }
    }
    let mut exceeded = false;
    let fields = serde_json::Deserializer::from_str(input)
        .deserialize_map(Record {
            limit,
            exceeded: &mut exceeded,
        })
        .map_err(|_| {
            if exceeded {
                JsonError::ResourceLimit
            } else {
                JsonError::Syntax
            }
        })?;
    let mut rest = input.strip_prefix('{').ok_or(JsonError::Syntax)?;
    for (i, (key, value)) in fields.iter().enumerate() {
        if i != 0 {
            rest = rest.strip_prefix(',').ok_or(JsonError::Syntax)?;
        } else {
            crate::record::check_first_key(key)?;
        }
        let encoded = serde_json::to_string(key).map_err(|_| JsonError::Syntax)?;
        rest = rest
            .strip_prefix(&encoded)
            .and_then(|s| s.strip_prefix(':'))
            .and_then(|s| s.strip_prefix(*value))
            .ok_or(JsonError::Syntax)?;
    }
    if rest != "}" {
        return Err(JsonError::Syntax);
    }
    Ok(fields)
}

pub(crate) fn number_limit(text: &str, limits: &JsonLimits) -> Result<(), JsonError> {
    if text.len() > limits.max_number_bytes {
        return Err(JsonError::ResourceLimit);
    }
    if let Some(maximum) = limits.max_abs_exponent
        && let Some((_, exponent)) = text.split_once(['e', 'E'])
    {
        let absolute = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
        if absolute.parse::<usize>().ok().is_none_or(|n| n > maximum) {
            return Err(JsonError::ResourceLimit);
        }
    }
    Ok(())
}

pub(crate) fn count_node(
    depth: usize,
    nodes: &mut usize,
    limits: &JsonLimits,
) -> Result<(), JsonError> {
    *nodes = nodes.checked_add(1).ok_or(JsonError::ResourceLimit)?;
    if depth > limits.max_depth || *nodes > limits.max_nodes {
        Err(JsonError::ResourceLimit)
    } else {
        Ok(())
    }
}

fn read(
    text: &str,
    depth: usize,
    nodes: &mut usize,
    limits: &JsonLimits,
    work_left: &mut Option<usize>,
) -> Result<Value, JsonError> {
    count_node(depth, nodes, limits)?;
    if let Some(left) = work_left {
        *left = left
            .checked_sub(text.len())
            .ok_or(JsonError::ResourceLimit)?;
    }
    match text.as_bytes().first() {
        Some(b'{') => {
            let fields = read_members(
                text,
                limits.max_object_members.min(limits.max_nodes - *nodes),
            )?;
            // 大对象由有序成员一次构建，避免按升序逐键插入引起反复分裂。
            if fields.len() >= 12 {
                let mut entries = Vec::with_capacity(fields.len().min(limits.max_nodes - *nodes));
                for (key, value) in fields {
                    entries.push((key, read(value, depth + 1, nodes, limits, work_left)?));
                }
                return Ok(Value::Object(Map::from_iter(entries)));
            }
            let mut values = Map::new();
            for (key, value) in fields {
                values.insert(key, read(value, depth + 1, nodes, limits, work_left)?);
            }
            Ok(Value::Object(values))
        }
        Some(b'[') => {
            let mut rest = children(text, '[', ']')?;
            let mut values = Vec::new();
            while !rest.is_empty() {
                if !values.is_empty() {
                    rest = rest.strip_prefix(',').ok_or(JsonError::Syntax)?;
                }
                let (_, raw) = take::<IgnoredAny>(&mut rest)?;
                let value = read(raw, depth + 1, nodes, limits, work_left)?;
                if values.len() == values.capacity() {
                    let remaining = limits.max_nodes - *nodes + 1;
                    values
                        .try_reserve_exact(remaining.min(values.len().max(8)))
                        .map_err(|_| JsonError::ResourceLimit)?;
                }
                values.push(value);
            }
            values.shrink_to_fit();
            Ok(Value::Array(values))
        }
        Some(b'"') => serde_json::from_str(text)
            .map(Value::String)
            .map_err(|_| JsonError::Syntax),
        Some(b't') => Ok(Value::Bool(true)),
        Some(b'f') => Ok(Value::Bool(false)),
        Some(b'n') => Ok(Value::Null),
        _ => {
            number_limit(text, limits)?;
            serde_json::from_str::<Number>(text)
                .map(Value::Number)
                .map_err(|_| JsonError::Syntax)
        }
    }
}

fn decode<'a>(
    input: &'a [u8],
    limits: &JsonLimits,
    max_work: Option<usize>,
) -> Result<(&'a str, Value), JsonError> {
    if input.len() > limits.max_input_bytes {
        return Err(JsonError::ResourceLimit);
    }
    let mut work_left = max_work
        .map(|work| {
            work.checked_sub(input.len())
                .ok_or(JsonError::ResourceLimit)
        })
        .transpose()?;
    let text = std::str::from_utf8(input).map_err(|_| JsonError::Syntax)?;
    serde_json::from_str::<IgnoredAny>(text).map_err(|_| JsonError::Syntax)?;
    let value = read(text.trim(), 0, &mut 0, limits, &mut work_left)?;
    Ok((text, value))
}

fn parse_document(
    input: &[u8],
    limits: &JsonLimits,
    max_work: Option<usize>,
) -> Result<Document, JsonError> {
    let (text, value) = decode(input, limits, max_work)?;
    Ok(Document {
        raw: text.into(),
        value,
    })
}

pub fn parse(input: &[u8], limits: &JsonLimits) -> Result<Document, JsonError> {
    parse_document(input, limits, None)
}

/// 另对初始输入和每个已访问值的原始 UTF-8 字节数设置累计工作上限。
pub fn parse_with_work_limit(
    input: &[u8],
    limits: &JsonLimits,
    max_work: usize,
) -> Result<Document, JsonError> {
    parse_document(input, limits, Some(max_work))
}

/// 严格解析 JSON 值。已保留原始输入的调用方可以直接取得结果，避免复制原文。
pub fn parse_value(input: &[u8], limits: &JsonLimits) -> Result<Value, JsonError> {
    decode(input, limits, None).map(|(_, value)| value)
}

/// 以与 parse_with_work_limit 相同的累计预算解析，直接返回值。
pub fn parse_value_with_work_limit(
    input: &[u8],
    limits: &JsonLimits,
    max_work: usize,
) -> Result<Value, JsonError> {
    decode(input, limits, Some(max_work)).map(|(_, value)| value)
}

pub(crate) fn check_object_members(len: usize, limits: &JsonLimits) -> Result<(), JsonError> {
    if len > limits.max_object_members {
        return Err(JsonError::ResourceLimit);
    }
    Ok(())
}

pub(crate) fn check_value(
    value: &Value,
    limits: &JsonLimits,
    excluded_root_member: Option<&str>,
) -> Result<(), JsonError> {
    check_value_at(value, 0, limits, excluded_root_member).map(|_| ())
}

pub(crate) fn check_value_at(
    value: &Value,
    depth: usize,
    limits: &JsonLimits,
    excluded_root_member: Option<&str>,
) -> Result<usize, JsonError> {
    fn visit(
        value: &Value,
        depth: usize,
        nodes: &mut usize,
        limits: &JsonLimits,
        excluded_member: Option<&str>,
    ) -> Result<(), JsonError> {
        count_node(depth, nodes, limits)?;
        match value {
            Value::Number(n) => number_limit(n.as_str(), limits),
            Value::Array(items) => items
                .iter()
                .try_for_each(|v| visit(v, depth + 1, nodes, limits, None)),
            Value::Object(fields) => {
                let excluded = excluded_member.is_some_and(|key| fields.contains_key(key));
                check_object_members(fields.len() - usize::from(excluded), limits)?;
                fields
                    .iter()
                    .filter(|(key, _)| Some(key.as_str()) != excluded_member)
                    .try_for_each(|(_, v)| visit(v, depth + 1, nodes, limits, None))
            }
            _ => Ok(()),
        }
    }
    let mut nodes = 0;
    visit(value, depth, &mut nodes, limits, excluded_root_member)?;
    Ok(nodes)
}
