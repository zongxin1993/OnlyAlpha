use crate::{Document, JsonError, JsonLimits, Map, Number, Value};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};
use serde_json::value::RawValue;
use std::collections::BTreeMap;

const DUPLICATE: &str = "duplicate JSON object key";

struct Fields<'a>(BTreeMap<String, &'a RawValue>);
impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Fields<'de>;
            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut fields = BTreeMap::new();
                while let Some(key) = access.next_key::<String>()? {
                    if fields.contains_key(&key) {
                        return Err(serde::de::Error::custom(DUPLICATE));
                    }
                    fields.insert(key, access.next_value::<&RawValue>()?);
                }
                Ok(Fields(fields))
            }
        }
        deserializer.deserialize_map(Object)
    }
}

impl Document {
    /// 返回对象直接成员的原始字面量，字段名按 JSON 转义解码。文档已通过严格解析。
    pub fn object_fields(&self) -> Result<BTreeMap<String, &str>, JsonError> {
        Ok(self
            .raw_object_fields()?
            .into_iter()
            .map(|(key, value)| (key, value.get()))
            .collect())
    }

    /// 为使用 Serde 原始字面量的已类型化接口提供直接对象成员。
    pub fn raw_object_fields(&self) -> Result<BTreeMap<String, &RawValue>, JsonError> {
        read_fields(self.raw())
    }
}

fn read_fields(input: &str) -> Result<BTreeMap<String, &RawValue>, JsonError> {
    serde_json::from_str::<Fields<'_>>(input)
        .map(|fields| fields.0)
        .map_err(|error| {
            if error.to_string().starts_with(DUPLICATE) {
                JsonError::DuplicateKey
            } else {
                JsonError::Syntax
            }
        })
}

/// 读取 RawValue 的直接对象成员，拒绝解码后的重复键。全树校验使用 parse。
pub fn raw_object_fields(input: &RawValue) -> Result<BTreeMap<String, &RawValue>, JsonError> {
    read_fields(input.get())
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

fn count_node(depth: usize, nodes: &mut usize, limits: &JsonLimits) -> Result<(), JsonError> {
    *nodes = nodes.checked_add(1).ok_or(JsonError::ResourceLimit)?;
    if depth > limits.max_depth || *nodes > limits.max_nodes {
        Err(JsonError::ResourceLimit)
    } else {
        Ok(())
    }
}

fn read(
    raw: &RawValue,
    depth: usize,
    nodes: &mut usize,
    limits: &JsonLimits,
    work_left: &mut Option<usize>,
) -> Result<Value, JsonError> {
    count_node(depth, nodes, limits)?;
    let text = raw.get();
    if let Some(left) = work_left {
        *left = left
            .checked_sub(text.len())
            .ok_or(JsonError::ResourceLimit)?;
    }
    match text.as_bytes().first() {
        Some(b'{') => {
            let fields = read_fields(text)?;
            check_object_members(fields.len(), limits)?;
            let mut values = Map::new();
            for (key, value) in fields {
                values.insert(key, read(value, depth + 1, nodes, limits, work_left)?);
            }
            Ok(Value::Object(values))
        }
        Some(b'[') => {
            let items: Vec<&RawValue> =
                serde_json::from_str(text).map_err(|_| JsonError::Syntax)?;
            items
                .into_iter()
                .map(|item| read(item, depth + 1, nodes, limits, work_left))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array)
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
    let raw: &RawValue = serde_json::from_slice(input).map_err(|_| JsonError::Syntax)?;
    let value = read(raw, 0, &mut 0, limits, &mut work_left)?;
    let text = std::str::from_utf8(input).map_err(|_| JsonError::Syntax)?;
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

fn check_object_members(len: usize, limits: &JsonLimits) -> Result<(), JsonError> {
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
    visit(value, 0, &mut 0, limits, excluded_root_member)
}
