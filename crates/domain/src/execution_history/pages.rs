//! 冻结分钟经济结果 V2。行号是从零开始的全局位置，页界不参与交易决策。
use super::{HistoryError, record_array_digest};
use onlyalpha_json::{compact_matches, compact_text, parse_record};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const ECONOMIC_PAGE_ROWS: usize = 128;

#[derive(Default)]
pub struct EconomicPages {
    pending: Vec<Value>,
    pages: Vec<Value>,
    count: usize,
}

impl EconomicPages {
    pub fn push(&mut self, row: Value) {
        self.pending.push(row);
        self.count += 1;
        if self.pending.len() == ECONOMIC_PAGE_ROWS {
            self.seal();
        }
    }

    /// 仅借用已封存的完整页，供写入方增量计量。尾页在 finish 时才交付。
    pub fn sealed_pages(&self) -> &[Value] {
        &self.pages
    }

    /// 按从零开始的全局行号读取已写入的原件。已封页校验整页，待封行返回独立副本。
    pub fn get(&self, index: usize) -> Result<Value, HistoryError> {
        if index >= self.count {
            return Err(HistoryError::Sequence);
        }
        let page = index / ECONOMIC_PAGE_ROWS;
        let offset = index % ECONOMIC_PAGE_ROWS;
        if let Some(record) = self.pages.get(page) {
            let mut rows = decode_page(record, page * ECONOMIC_PAGE_ROWS, ECONOMIC_PAGE_ROWS)?;
            return Ok(rows.swap_remove(offset));
        }
        self.pending
            .get(offset)
            .cloned()
            .ok_or(HistoryError::Sequence)
    }

    fn seal(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let count = self.pending.len();
        let rows = Value::Array(std::mem::take(&mut self.pending));
        let body = compact_text(&rows);
        let mut page = json!({"first":self.count-count,"count":count,
            "sha256":super::digest_hex(&Sha256::digest(body.as_bytes()))});
        page["body"] = super::encode_page_body(body.as_bytes());
        self.pages.push(page);
    }

    pub fn finish(mut self) -> Value {
        self.seal();
        let mut record = json!({"schema_version":2,"count":self.count});
        record["pages"] = Value::Array(self.pages);
        record
    }

    /// 只对本次生成的原件建立目录，不重新解码上一页。
    pub fn finish_with_reference(mut self, source: &str) -> (Value, Value) {
        self.seal();
        let reference = directory(source, self.count, &self.pages);
        (self.finish(), reference)
    }

    pub fn encode(rows: impl IntoIterator<Item = Value>) -> Value {
        let mut builder = Self::default();
        for row in rows {
            builder.push(row);
        }
        builder.finish()
    }
}

fn decode_page(page: &Value, first: usize, count: usize) -> Result<Vec<Value>, HistoryError> {
    let invalid = HistoryError::InvalidRecord;
    // 每个 TradingInput 仍限 65,536 字节，事实另含全局序号、交易身份及 JSON 字段。
    const MAX_PAGE_BYTES: usize = ECONOMIC_PAGE_ROWS * (65536 + 128 + 1) + 1;
    let raw = super::decode_page_body(&page["body"], MAX_PAGE_BYTES)?;
    let bytes = raw.as_slice();
    if page.as_object().map(|m| m.len()) != Some(4)
        || page["first"] != first
        || page["count"] != count
        || page["sha256"] != super::digest_hex(&Sha256::digest(bytes))
    {
        return Err(invalid);
    }
    let value = parse_record(bytes, bytes.len()).map_err(|_| invalid)?;
    if !compact_matches(&value, bytes) {
        return Err(invalid);
    }
    match value {
        Value::Array(rows) if rows.len() == count => Ok(rows),
        _ => Err(invalid),
    }
}

fn directory(source: &str, count: usize, pages: &[Value]) -> Value {
    let mut reference = json!({"schema_version":2,"source":source,"count":count});
    reference["pages"] = Value::Array(
        pages
            .iter()
            .map(
                |page| json!({"first":page["first"],"count":page["count"],"sha256":page["sha256"]}),
            )
            .collect(),
    );
    reference
}

/// 逐页核对实际原文、完整页序和规范编码后生成目录。来源的全量身份由所属模块另行核对。
pub fn verified_page_reference(source: &str, record: &Value) -> Result<Value, HistoryError> {
    let count = record["count"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(HistoryError::InvalidRecord)?;
    for row in economic_page_rows(record, count)? {
        row?;
    }
    let pages = record["pages"]
        .as_array()
        .ok_or(HistoryError::InvalidRecord)?;
    Ok(directory(source, count, pages))
}

/// 仅从已复演的原始输入推导引用，不能用被核对成员自报的摘要替代。
pub fn page_reference(source: &str, rows: &[&Value]) -> Value {
    let mut pages = Vec::with_capacity(rows.len().div_ceil(ECONOMIC_PAGE_ROWS));
    for (index, chunk) in rows.chunks(ECONOMIC_PAGE_ROWS).enumerate() {
        pages.push(json!({"first":index*ECONOMIC_PAGE_ROWS,"count":chunk.len(),"sha256":record_array_digest(chunk.iter().copied())}));
    }
    let mut record = json!({"schema_version":2,"source":source,"count":rows.len()});
    record["pages"] = Value::Array(pages);
    record
}

/// 各页原文按消费顺序解码。必须消费到末行才能证明全量内容。
pub fn economic_page_rows(
    record: &Value,
    expected: usize,
) -> Result<impl Iterator<Item = Result<Value, HistoryError>> + '_, HistoryError> {
    economic_page_range(record, expected, 0..expected)
}

/// 读取全局行号的半开区间，每个覆盖页仍核对完整原文。区间以外的页不提供任何证明。
pub fn economic_page_range(
    record: &Value,
    expected: usize,
    range: std::ops::Range<usize>,
) -> Result<impl Iterator<Item = Result<Value, HistoryError>> + '_, HistoryError> {
    let invalid = HistoryError::InvalidRecord;
    let pages = record["pages"].as_array().ok_or(invalid)?;
    if range.start > range.end
        || range.end > expected
        || record.as_object().map(|m| m.len()) != Some(3)
        || record["schema_version"] != 2
        || record["count"] != expected
        || pages.len() != expected.div_ceil(ECONOMIC_PAGE_ROWS)
    {
        return Err(invalid);
    }
    let begin = range.start / ECONOMIC_PAGE_ROWS;
    let end = if range.is_empty() {
        begin
    } else {
        range.end.div_ceil(ECONOMIC_PAGE_ROWS)
    };
    let selected = pages.get(begin..end).ok_or(invalid)?;
    Ok(selected.iter().enumerate().flat_map(move |(offset, page)| {
        let first = (begin + offset) * ECONOMIC_PAGE_ROWS;
        let count = (expected - first).min(ECONOMIC_PAGE_ROWS);
        match decode_page(page, first, count) {
            Ok(rows) => rows
                .into_iter()
                .take(range.end - first)
                .skip(range.start.saturating_sub(first))
                .map(Ok)
                .collect::<Vec<_>>(),
            Err(e) => vec![Err(e)],
        }
    }))
}
