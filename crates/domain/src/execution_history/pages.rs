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
        let mut reference = json!({"schema_version":2,"source":source,"count":self.count});
        reference["pages"] = Value::Array(
            self.pages
                .iter()
                .map(|page| {
                    json!({
                        "first":page["first"],"count":page["count"],"sha256":page["sha256"]
                    })
                })
                .collect(),
        );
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
    let invalid = HistoryError::InvalidRecord;
    let pages = record["pages"].as_array().ok_or(invalid)?;
    if record.as_object().map(|m| m.len()) != Some(3)
        || record["schema_version"] != 2
        || record["count"] != expected
        || pages.len() != expected.div_ceil(ECONOMIC_PAGE_ROWS)
    {
        return Err(invalid);
    }
    Ok(pages.iter().enumerate().flat_map(move |(index, page)| {
        let decode = || {
            let first = index * ECONOMIC_PAGE_ROWS;
            let count = (expected - first).min(ECONOMIC_PAGE_ROWS);
            // 单条 TradingInput 至多 65,536 字节，页内另计逗号和方括号。
            let raw = super::decode_page_body(&page["body"], ECONOMIC_PAGE_ROWS * (65536 + 1) + 1)?;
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
        };
        match decode() {
            Ok(rows) => rows.into_iter().map(Ok).collect::<Vec<_>>(),
            Err(e) => vec![Err(e)],
        }
    }))
}
