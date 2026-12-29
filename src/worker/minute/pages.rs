//! 分钟因果证据 V2。页宽只决定规范编码，执行分段可以独立变化。
//! 不保留整段历史的 JSON 节点。复核时每次只展开一页，并按原数组字节核对来源。
use onlyalpha_domain::execution_history::{EconomicPages, decode_page_body};
use onlyalpha_json::{Value, compact_matches, parse_record};
use onlyalpha_wasm_host::sha256_hex;
use sha2::{Digest, Sha256};

pub(crate) const WIDTH: usize = onlyalpha_runtime::trading::backtest::MINUTE_EVIDENCE_PAGE_ROWS;
const MAX_BYTES: usize = 1 << 20;

#[derive(Default)]
pub(crate) struct Builder(EconomicPages);
impl Builder {
    pub(crate) fn push(&mut self, row: Value) {
        self.0.push(row);
    }
    pub(crate) fn sealed_pages(&self) -> &[Value] {
        self.0.sealed_pages()
    }
    pub(crate) fn finish(self) -> Value {
        self.0.finish()["pages"].take()
    }
}

pub(crate) fn rows<'a>(
    pages: &'a [Value],
    count: usize,
    original: Option<&str>,
) -> Result<impl Iterator<Item = Result<Value, String>> + 'a, String> {
    read_pages(pages, count, 0..count, original)
}

// 首轮已独立核对全数组摘要。重开时仍校验覆盖区间内的完整压缩页，
// 包括与前后执行页相交的边缘行。Runtime 另核对每个交易页的原件身份。
pub(super) fn range(
    pages: &[Value],
    count: usize,
    requested: std::ops::Range<usize>,
) -> Result<impl Iterator<Item = Result<Value, String>> + '_, String> {
    read_pages(pages, count, requested, None)
}

fn read_pages<'a>(
    pages: &'a [Value],
    count: usize,
    requested: std::ops::Range<usize>,
    original: Option<&str>,
) -> Result<impl Iterator<Item = Result<Value, String>> + 'a, String> {
    if requested.start >= requested.end
        || requested.end > count
        || pages.len() != count.div_ceil(WIDTH)
    {
        return Err("MINUTE_PAGE_COUNT".into());
    }
    let base = requested.start / WIDTH;
    let pages = &pages[base..requested.end.div_ceil(WIDTH)];
    for (index, page) in pages.iter().enumerate() {
        let first = (base + index) * WIDTH;
        if page.as_object().map(|o| o.len()) != Some(4)
            || page["first"] != first
            || page["count"] != (count - first).min(WIDTH)
            || !page["body"].is_object()
        {
            return Err("MINUTE_PAGE_BINDING".into());
        }
    }
    let original = original.map(str::to_owned);
    let mut hash = Sha256::new();
    hash.update(b"[");
    Ok(pages.iter().enumerate().flat_map(move |(index, page)| {
        let mut read = || -> Result<Vec<Value>, String> {
            let raw = decode_page_body(&page["body"], MAX_BYTES).map_err(|_| "MINUTE_PAGE_BODY")?;
            if page["sha256"] != sha256_hex(&raw) {
                return Err("MINUTE_PAGE_BINDING".into());
            }
            let value = parse_record(&raw, MAX_BYTES).map_err(|_| "MINUTE_PAGE_ENCODING")?;
            if !compact_matches(&value, &raw) {
                return Err("MINUTE_PAGE_ENCODING".into());
            }
            let Value::Array(rows) = value else {
                return Err("MINUTE_PAGE_ENCODING".into());
            };
            if page["count"] != rows.len() {
                return Err("MINUTE_PAGE_COUNT".into());
            }
            if let Some(expected) = &original {
                if index > 0 {
                    hash.update(b",");
                }
                hash.update(&raw[1..raw.len() - 1]);
                if index + 1 == pages.len() {
                    hash.update(b"]");
                    let actual: String = hash
                        .finalize_reset()
                        .iter()
                        .map(|v| format!("{v:02x}"))
                        .collect();
                    if actual != *expected {
                        return Err("MINUTE_ORIGINAL_DIGEST".into());
                    }
                }
            }
            Ok(rows)
        };
        match read() {
            Ok(rows) => {
                let first = (base + index) * WIDTH;
                rows.into_iter()
                    .take(requested.end - first)
                    .skip(requested.start.saturating_sub(first))
                    .map(Ok)
                    .collect::<Vec<_>>()
            }
            Err(e) => vec![Err(e)],
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_domain::execution_history::record_digest;
    use onlyalpha_json::json;

    #[test]
    fn page_sequence_preserves_flat_digest_and_rejects_substitutions() {
        let original = Value::Array((0..259).map(|i| json!({"i":i,"price":"1.00"})).collect());
        let mut b = Builder::default();
        for row in original.as_array().unwrap() {
            b.push(row.clone());
        }
        let mut packed = b.finish();
        let pages = packed.as_array_mut().unwrap();
        let digest = record_digest(&original);
        let read = |p: &[Value]| rows(p, 259, Some(&digest))?.collect::<Result<Vec<_>, String>>();
        assert_eq!(Value::Array(read(pages).unwrap()), original);
        let partial =
            |pages: &[Value]| range(pages, 259, 126..257)?.collect::<Result<Vec<_>, String>>();
        assert_eq!(
            partial(pages).unwrap(),
            original.as_array().unwrap()[126..257]
        );
        assert!(range(pages, 259, 0..260).is_err());
        assert!(read(&pages[..2]).is_err());
        pages.swap(0, 1);
        assert!(partial(pages).is_err());
        assert!(read(pages).is_err());
        pages.swap(0, 1);
        // 提交者重算了被替换页的散列，完整来源摘要仍不匹配。
        pages[2]["body"] = onlyalpha_domain::execution_history::encode_page_body(b"[1,2,3]");
        pages[2]["sha256"] = json!(sha256_hex(b"[1,2,3]"));
        assert_eq!(read(pages).unwrap_err(), "MINUTE_ORIGINAL_DIGEST");
        pages[2]["body"] = json!("[1,2,3]");
        assert!(rows(pages, 259, None).is_err());
        pages[2]["sha256"] = json!(sha256_hex(b"[1,2,3]"));
        assert!(partial(pages).is_err());
        assert!(read(pages).is_err());
        pages[2]["body"] = onlyalpha_domain::execution_history::encode_page_body(b"[1, 2,3]");
        pages[2]["sha256"] = json!(sha256_hex(b"[1, 2,3]"));
        assert!(
            rows(pages, 259, None)
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .is_err()
        );
    }
}
