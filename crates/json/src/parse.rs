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
        let fields: Fields<'_> = serde_json::from_str(self.raw()).map_err(|_| JsonError::Syntax)?;
        Ok(fields.0)
    }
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
) -> Result<Value, JsonError> {
    count_node(depth, nodes, limits)?;
    let text = raw.get();
    match text.as_bytes().first() {
        Some(b'{') => {
            let fields: Fields<'_> = serde_json::from_str(text).map_err(|e| {
                if e.to_string().starts_with(DUPLICATE) {
                    JsonError::DuplicateKey
                } else {
                    JsonError::Syntax
                }
            })?;
            check_object_members(fields.0.len(), limits)?;
            let mut values = Map::new();
            for (key, value) in fields.0 {
                values.insert(key, read(value, depth + 1, nodes, limits)?);
            }
            Ok(Value::Object(values))
        }
        Some(b'[') => {
            let items: Vec<&RawValue> =
                serde_json::from_str(text).map_err(|_| JsonError::Syntax)?;
            items
                .into_iter()
                .map(|item| read(item, depth + 1, nodes, limits))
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

fn decode<'a>(input: &'a [u8], limits: &JsonLimits) -> Result<(&'a str, Value), JsonError> {
    if input.len() > limits.max_input_bytes {
        return Err(JsonError::ResourceLimit);
    }
    let raw: &RawValue = serde_json::from_slice(input).map_err(|_| JsonError::Syntax)?;
    let value = read(raw, 0, &mut 0, limits)?;
    let text = std::str::from_utf8(input).map_err(|_| JsonError::Syntax)?;
    Ok((text, value))
}

pub fn parse(input: &[u8], limits: &JsonLimits) -> Result<Document, JsonError> {
    let (text, value) = decode(input, limits)?;
    Ok(Document {
        raw: text.into(),
        value,
    })
}

/// 严格解析 JSON 值。已保留原始输入的调用方可以直接取得结果，避免复制原文。
pub fn parse_value(input: &[u8], limits: &JsonLimits) -> Result<Value, JsonError> {
    decode(input, limits).map(|(_, value)| value)
}

fn check_object_members(len: usize, limits: &JsonLimits) -> Result<(), JsonError> {
    if len > limits.max_object_members {
        return Err(JsonError::ResourceLimit);
    }
    Ok(())
}

pub(crate) fn check_value(value: &Value, limits: &JsonLimits) -> Result<(), JsonError> {
    fn visit(
        value: &Value,
        depth: usize,
        nodes: &mut usize,
        limits: &JsonLimits,
    ) -> Result<(), JsonError> {
        count_node(depth, nodes, limits)?;
        match value {
            Value::Number(n) => number_limit(&n.to_string(), limits),
            Value::Array(items) => items
                .iter()
                .try_for_each(|v| visit(v, depth + 1, nodes, limits)),
            Value::Object(fields) => {
                check_object_members(fields.len(), limits)?;
                fields
                    .values()
                    .try_for_each(|v| visit(v, depth + 1, nodes, limits))
            }
            _ => Ok(()),
        }
    }
    visit(value, 0, &mut 0, limits)
}
