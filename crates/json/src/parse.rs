use crate::{Document, JsonError, JsonLimits, Map, Number, Value};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor},
};
use serde_json::value::RawValue;
use std::collections::BTreeMap;

const DUPLICATE: &str = "duplicate JSON object key";

// 规范正文的键已经有序。直接收集连续成员，首次逆序才需要树索引。
// 仍然在读取重复成员的值之前报错，子项始终按解码后的键顺序处理。
struct Fields<'a>(Vec<(String, &'a RawValue)>);
impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Fields<'de>;
            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
                let mut fields: Vec<(String, &'de RawValue)> = Vec::new();
                while let Some(key) = access.next_key::<String>()? {
                    if let Some((last, _)) = fields.last()
                        && key <= *last
                    {
                        let mut sorted = BTreeMap::from_iter(fields);
                        let mut next = Some(key);
                        while let Some(key) = next {
                            let std::collections::btree_map::Entry::Vacant(entry) =
                                sorted.entry(key)
                            else {
                                return Err(serde::de::Error::custom(DUPLICATE));
                            };
                            entry.insert(access.next_value::<&RawValue>()?);
                            next = access.next_key::<String>()?;
                        }
                        return Ok(Fields(sorted.into_iter().collect()));
                    }
                    fields.push((key, access.next_value::<&RawValue>()?));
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
    read_members(input).map(|fields| fields.into_iter().collect())
}

fn read_members(input: &str) -> Result<Vec<(String, &RawValue)>, JsonError> {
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

// 外层 RawValue 已核实语法。长数组按原顺序逐项读取，避免在完整结果之外
// 再分配与数组同长的原文引用表。短数组仍一次按实际元素数分配。
struct ArrayReader<'a> {
    failure: &'a mut Option<JsonError>,
    depth: usize,
    nodes: &'a mut usize,
    limits: &'a JsonLimits,
    work_left: &'a mut Option<usize>,
}

impl<'de> Visitor<'de> for ArrayReader<'_> {
    type Value = Value;

    fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("JSON array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut input: A) -> Result<Self::Value, A::Error> {
        let mut values = Vec::new();
        while let Some(item) = input.next_element::<&RawValue>()? {
            let value = match read(
                item,
                self.depth + 1,
                self.nodes,
                self.limits,
                self.work_left,
            ) {
                Ok(value) => value,
                Err(error) => {
                    *self.failure = Some(error);
                    return Err(serde::de::Error::custom("invalid array member"));
                }
            };
            if values.len() == values.capacity() {
                let remaining = self.limits.max_nodes - *self.nodes + 1;
                if values
                    .try_reserve_exact(remaining.min(values.len().max(8)))
                    .is_err()
                {
                    *self.failure = Some(JsonError::ResourceLimit);
                    return Err(serde::de::Error::custom("array allocation failed"));
                }
            }
            values.push(value);
        }
        values.shrink_to_fit();
        Ok(Value::Array(values))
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
            let fields = read_members(text)?;
            check_object_members(fields.len(), limits)?;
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
        // 只在浅层保留活动的 Serde 访问器，深层沿用原读取路径，避免递归叠加解析栈。
        Some(b'[') if depth <= 4 && text.len() >= 64 * 1024 => {
            let mut input = serde_json::Deserializer::from_str(text);
            let mut failure = None;
            (&mut input)
                .deserialize_seq(ArrayReader {
                    failure: &mut failure,
                    depth,
                    nodes,
                    limits,
                    work_left,
                })
                .map_err(|_| failure.unwrap_or(JsonError::Syntax))
        }
        Some(b'[') => {
            let items: Vec<&RawValue> =
                serde_json::from_str(text).map_err(|_| JsonError::Syntax)?;
            let mut values = Vec::with_capacity(items.len().min(limits.max_nodes - *nodes));
            for item in items {
                values.push(read(item, depth + 1, nodes, limits, work_left)?);
            }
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
