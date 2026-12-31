//! 有限执行中各所有者共用的不可变命令前缀。只负责顺序和原件，不授予任何执行权限。
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Borrow, sync::Arc};

// 版本 1 的切分点只取决于原件。大于目标的合法单件单独成段。
const SEGMENT_RECORDS: usize = 64;
mod codec;
mod pages;
pub use codec::{decode_page_body, encode_page_body};
pub use pages::{
    ECONOMIC_PAGE_ROWS, EconomicPages, economic_page_range, economic_page_rows, page_reference,
    verified_page_reference,
};
const SEGMENT_BYTES: usize = 1 << 20;

/// 用已收到的原件长度约束检查点解析。每个节点及每个成员至少占一个字节。
/// 不接受头部声明值。单次命令和数字仍须落在单件边界内，索引由所有者重放核对。
pub const fn checkpoint_limits(bytes: usize) -> onlyalpha_json::JsonLimits {
    onlyalpha_json::JsonLimits {
        max_input_bytes: bytes,
        max_output_bytes: bytes,
        max_depth: 127,
        max_nodes: bytes,
        max_object_members: bytes,
        max_errors: 1,
        max_number_bytes: 16 << 10,
        max_abs_exponent: None,
    }
}

/// 按紧凑对象的原始键序写入已核验的字段。大成员通过借用参与身份计算。
pub fn record_object_digest(fields: &std::collections::BTreeMap<&str, &Value>) -> String {
    stream_digest(|writer| serde_json::to_writer(writer, fields)).expect("validated record fields")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryError {
    Sequence,
    InvalidRecord,
    Allocation,
}

// 索引页只按完整键排序，不参与历史切段、身份计算或检查点编码。
#[derive(Debug)]
struct ReceiptPage<K, V, C> {
    rows: Vec<Arc<(K, V)>>,
    derived: C,
}
const RECEIPTS_PER_PAGE: usize = 64;

/// 从组件原件重建的回执或成交关系索引。候选共享不可变绑定，追加只复制目标页的引用。
#[derive(Clone, Debug)]
pub struct ReceiptIndex<K, V = String, C = ()> {
    pages: Vec<Arc<ReceiptPage<K, V, C>>>,
    length: usize,
}

impl<K, V, C> Default for ReceiptIndex<K, V, C> {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            length: 0,
        }
    }
}

impl<K: Ord, V, C> ReceiptIndex<K, V, C> {
    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    // 每页非空。小于最小键的插入也归第一页。
    fn page<Q: Ord + ?Sized>(&self, key: &Q) -> usize
    where
        K: Borrow<Q>,
    {
        self.pages
            .partition_point(|page| page.rows[0].0.borrow() <= key)
            .saturating_sub(1)
    }

    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let rows = &self.pages.get(self.page(key))?.rows;
        let at = rows
            .binary_search_by(|item| item.0.borrow().cmp(key))
            .ok()?;
        Some(&rows[at].1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.page_views().flat_map(|(rows, _)| rows)
    }

    /// 每页派生值只随该不可变页共享。插入或拆页会为所有变动页重新初始化派生值。
    pub fn page_views(
        &self,
    ) -> impl Iterator<Item = (impl ExactSizeIterator<Item = (&K, &V)>, &C)> {
        self.pages.iter().map(|page| {
            (
                page.rows.iter().map(|item| (&item.0, &item.1)),
                &page.derived,
            )
        })
    }

    /// 调用方先按所属契约判定重复或冲突。已绑定的键不能改绑不同的值。
    pub fn bind(&mut self, key: K, value: V) -> Result<(), HistoryError>
    where
        V: Eq,
        C: Default,
    {
        self.bind_after(key, value, || Ok(()))
    }

    /// 所有可失败的页准备先完成。新回执只在命令原件成功追加后生效。
    /// 重复或冲突的回执不会触发追加。
    pub fn bind_after(
        &mut self,
        key: K,
        value: V,
        append: impl FnOnce() -> Result<(), HistoryError>,
    ) -> Result<(), HistoryError>
    where
        V: Eq,
        C: Default,
    {
        let page = self.page(&key);
        let offset = match self.pages.get(page).map(Arc::as_ref) {
            None => 0,
            Some(ReceiptPage { rows, .. }) => {
                match rows.binary_search_by(|item| item.0.cmp(&key)) {
                    Ok(i) if rows[i].1 == value => return Ok(()),
                    Ok(_) => return Err(HistoryError::InvalidRecord),
                    Err(i) => i,
                }
            }
        };
        let length = self.length.checked_add(1).ok_or(HistoryError::Sequence)?;
        let count = self.pages.get(page).map_or(0, |page| page.rows.len());
        if count == 0 || count == RECEIPTS_PER_PAGE {
            self.pages
                .try_reserve(1)
                .map_err(|_| HistoryError::Allocation)?;
        }
        // 在替换页之前完成全部可变长度分配。候选只复制这一页的引用。
        let mut rows = Vec::new();
        rows.try_reserve_exact(count + 1)
            .map_err(|_| HistoryError::Allocation)?;
        if let Some(original) = self.pages.get(page) {
            rows.extend(original.rows.iter().cloned());
        }
        rows.insert(offset, Arc::new((key, value)));
        let new_page = |rows| {
            Arc::new(ReceiptPage {
                rows,
                derived: C::default(),
            })
        };
        let right = if count == RECEIPTS_PER_PAGE {
            let split = RECEIPTS_PER_PAGE / 2;
            let mut right = Vec::new();
            right
                .try_reserve_exact(rows.len() - split)
                .map_err(|_| HistoryError::Allocation)?;
            right.extend(rows.drain(split..));
            Some(new_page(right))
        } else {
            None
        };
        let left = new_page(rows);
        append()?;
        if let Some(right) = right {
            self.pages.insert(page + 1, right);
        }
        if count == 0 {
            self.pages.push(left);
        } else {
            self.pages[page] = left;
        }
        self.length = length;
        Ok(())
    }
}

/// 仅保留最近一次逐项相等的两组成交关系。不能从序号、摘要或外部记录构造。
#[derive(Clone, Default)]
pub struct TradeRelationMatch {
    previous: Option<Arc<[ReceiptIndex<String, Value>; 2]>>,
}

impl TradeRelationMatch {
    /// 两边的键和值均为不可变的拥有型数据。只有同一对页仍在原处才可略过比较。
    /// 分页方式不同也允许内容相同，此时从头按完整键序比较。
    pub fn verify(
        &mut self,
        left: &ReceiptIndex<String, Value>,
        right: &ReceiptIndex<String, Value>,
    ) -> bool {
        if left.len() != right.len() {
            return false;
        }
        let pages = || left.pages.iter().zip(&right.pages);
        let aligned = left.pages.len() == right.pages.len()
            && pages().all(|(a, b)| a.rows.len() == b.rows.len());
        if !aligned {
            // 旧页边界也必须对齐，才能证明一对页曾经相等。
            self.previous = None;
            return left.iter().eq(right.iter());
        }
        let mut changed = false;
        for (index, (a, b)) in pages().enumerate() {
            if self.previous.as_ref().is_some_and(|old| {
                old[0].pages.get(index).is_some_and(|p| Arc::ptr_eq(p, a))
                    && old[1].pages.get(index).is_some_and(|p| Arc::ptr_eq(p, b))
            }) {
                continue;
            }
            changed = true;
            if a.rows != b.rows {
                return false;
            }
        }
        if changed {
            self.previous = Some(Arc::new([left.clone(), right.clone()]));
        }
        true
    }
}

impl ReceiptIndex<String> {
    /// 输出与原有有序字符串映射相同的完整对象，不能用索引页取代原件。
    pub fn record(&self) -> Value {
        Value::Object(
            self.iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        )
    }
}

/// 通用配置保留原有的完整数组和准入计量。只有显式选择有限回放的组件才切段。
#[derive(Clone, Debug)]
pub enum CommandJournal {
    Continuous(Vec<Arc<Value>>),
    Segmented(ExecutionHistory),
}

impl CommandJournal {
    pub fn is_segmented(&self) -> bool {
        matches!(self, Self::Segmented(_))
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Continuous(rows) => rows.len(),
            Self::Segmented(history) => history.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Arc<Value>> {
        let (rows, history) = match self {
            Self::Continuous(rows) => (rows.as_slice(), None),
            Self::Segmented(history) => (&[][..], Some(history)),
        };
        rows.iter()
            .chain(history.into_iter().flat_map(ExecutionHistory::iter))
    }

    /// 对四字段组件检查点的完整紧凑原文计算 SHA-256。仅借用日志，不构造第二棵命令树。
    /// 版本、配置、状态均由组件提供，返回值不能用于恢复或代替原件。
    pub fn checkpoint_fingerprint(&self, version: u64, config: &Value, state: &Value) -> String {
        self.checkpoint_hash(version, config, state, false)
    }

    /// V5 现货无衍生品估值字典，空对象仍是原始检查点的一部分。
    pub fn spot_checkpoint5_fingerprint(&self, config: &Value, state: &Value) -> String {
        self.checkpoint_hash(5, config, state, true)
    }

    fn checkpoint_hash(&self, version: u64, config: &Value, state: &Value, spot5: bool) -> String {
        let mut hash = HashWriter(Sha256::new());
        let mut out = BufWriter::new(&mut hash);
        out.write_all(br#"{"config":"#).expect("hash");
        serde_json::to_writer(&mut out, config).expect("config");
        out.write_all(br#","journal":["#).expect("hash");
        for (index, entry) in self.iter().enumerate() {
            if index != 0 {
                out.write_all(b",").expect("hash");
            }
            serde_json::to_writer(&mut out, entry.as_ref()).expect("command");
        }
        out.write_all(b"]").expect("hash");
        if spot5 {
            out.write_all(br#","positions":{}"#).expect("hash");
        }
        write!(out, r#","schema_version":{version},"state":"#).expect("hash");
        serde_json::to_writer(&mut out, state).expect("state");
        out.write_all(b"}").expect("hash");
        out.flush().expect("hash");
        drop(out);
        digest_hex(&hash.0.finalize())
    }

    pub fn try_push(
        &mut self,
        record: Arc<Value>,
        runtime: Option<u64>,
        version: u64,
    ) -> Result<(), HistoryError> {
        match self {
            Self::Continuous(rows) => {
                rows.try_reserve(1).map_err(|_| HistoryError::Allocation)?;
                rows.push(record);
                Ok(())
            }
            Self::Segmented(history) => history.try_push(record, runtime, version),
        }
    }
}

impl std::ops::Index<usize> for CommandJournal {
    type Output = Arc<Value>;
    fn index(&self, index: usize) -> &Self::Output {
        match self {
            Self::Continuous(rows) => &rows[index],
            Self::Segmented(history) => history.get(index).expect("journal index out of range"),
        }
    }
}

#[derive(Clone, Debug)]
struct Entry {
    record: Arc<Value>,
    runtime: Option<u64>,
    version: u64,
}

#[derive(Clone, Debug)]
struct Segment {
    // 局部序号从 1 开始。首段的前摘要为空。
    first: usize,
    previous: Option<String>,
    bytes: usize,
    entries: Vec<Entry>,
}

/// 每个实例只对应一个组件及其经核验的完整配置。克隆共享封存段和记录原件。
#[derive(Clone, Debug)]
pub struct ExecutionHistory {
    component: &'static str,
    binding: Arc<str>,
    prefix: Vec<Arc<Segment>>,
    current: Segment,
    length: usize,
    bytes: usize,
    last_runtime: Option<u64>,
}

use std::io::{BufWriter, Write};
struct HashWriter(Sha256);
impl Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 按调用方写入的原始有序字节计算 SHA-256，写入失败时丢弃全部摘要状态。
pub fn stream_digest<E>(write: impl FnOnce(&mut dyn Write) -> Result<(), E>) -> Result<String, E> {
    let mut sink = HashWriter(Sha256::new());
    let mut writer = BufWriter::new(&mut sink);
    write(&mut writer)?;
    writer.flush().expect("hash");
    drop(writer);
    Ok(digest_hex(&sink.0.finalize()))
}

/// 对已核实的历史或经济结果按原紧凑表示逐段计算摘要，不保留另一份完整编码。
pub fn record_digest(value: &Value) -> String {
    stream_digest(|writer| serde_json::to_writer(writer, value)).expect("validated record")
}

/// 按紧凑 JSON 数组原文绑定一组借用的经济输入，不复制原件。
pub fn record_array_digest<'a>(values: impl IntoIterator<Item = &'a Value>) -> String {
    stream_digest(|writer| {
        writer.write_all(b"[")?;
        for (index, value) in values.into_iter().enumerate() {
            if index != 0 {
                writer.write_all(b",")?;
            }
            serde_json::to_writer(&mut *writer, value)?;
        }
        writer.write_all(b"]")
    })
    .expect("validated records")
}

/// 将已计算的摘要按原字节顺序展开为小写十六进制，保留前导零。
pub fn digest_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(HEX[usize::from(byte >> 4)] as char);
        text.push(HEX[usize::from(byte & 15)] as char);
    }
    text
}

impl ExecutionHistory {
    /// `config` 由组件在校验作用域和配置后提供，不能从历史段反推。
    pub fn new(component: &'static str, config: &Value) -> Self {
        Self {
            component,
            binding: record_digest(config).into(),
            prefix: Vec::new(),
            current: Segment {
                first: 1,
                previous: None,
                bytes: 0,
                entries: Vec::new(),
            },
            length: 0,
            bytes: 0,
            last_runtime: None,
        }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Arc<Value>> {
        self.blocks()
            .flat_map(|block| &block.entries)
            .map(|entry| &entry.record)
    }

    /// 与有序记录数组一样按零基下标查找。段号不是订单号。
    pub fn get(&self, index: usize) -> Option<&Arc<Value>> {
        if index >= self.length {
            return None;
        }
        let ordinal = index + 1;
        let block = if ordinal >= self.current.first {
            &self.current
        } else {
            let after = self.prefix.partition_point(|block| block.first <= ordinal);
            self.prefix.get(after.checked_sub(1)?)?.as_ref()
        };
        block
            .entries
            .get(ordinal - block.first)
            .map(|row| &row.record)
    }

    fn blocks(&self) -> impl DoubleEndedIterator<Item = &Segment> {
        self.prefix
            .iter()
            .map(Arc::as_ref)
            .chain((!self.current.entries.is_empty()).then_some(&self.current))
    }

    fn block_record(&self, ordinal: usize, block: &Segment) -> Value {
        let rows = block
            .entries
            .iter()
            .map(|entry| {
                Value::Array(vec![
                    json!(entry.runtime),
                    Value::from(entry.version),
                    entry.record.as_ref().clone(),
                ])
            })
            .collect::<Vec<_>>();
        let mut record = json!({
            "schema_version":1, "component":self.component,
            "configuration":self.binding.as_ref(), "segment":ordinal,
            "first":block.first, "last":block.first + (rows.len() - 1),
            "previous":block.previous, "record_bytes":block.bytes
        });
        record["records"] = Value::Array(rows);
        record
    }

    /// 仅在需要原件时物化。读取者必须以独立配置重放后逐段比对。
    pub fn segments(&self) -> Value {
        Value::Array(
            self.blocks()
                .enumerate()
                .map(|(i, block)| {
                    let mut record = self.block_record(i + 1, block);
                    record["digest"] = json!(record_digest(&record));
                    record
                })
                .collect(),
        )
    }

    /// 单件大小和领域合法性由各所有者先核对。累计字节计数不在切段时清零。
    /// 一次 Runtime 事件可以有多条本地记录，缺少外部序号时保留显式空值。
    pub fn try_push(
        &mut self,
        record: Arc<Value>,
        runtime_sequence: Option<u64>,
        state_version: u64,
    ) -> Result<(), HistoryError> {
        let length = self.length.checked_add(1).ok_or(HistoryError::Sequence)?;
        if runtime_sequence
            .zip(self.last_runtime)
            .is_some_and(|(now, last)| now < last)
            || self
                .current
                .entries
                .last()
                .is_some_and(|entry| state_version < entry.version)
        {
            return Err(HistoryError::Sequence);
        }
        onlyalpha_json::validate_record(&record).map_err(|_| HistoryError::InvalidRecord)?;
        let size = onlyalpha_json::compact_len(&record);
        let required = self.bytes.checked_add(size).ok_or(HistoryError::Sequence)?;
        let row = Entry {
            record,
            runtime: runtime_sequence,
            version: state_version,
        };
        let block = &self.current;
        if block.entries.len() == SEGMENT_RECORDS
            || (!block.entries.is_empty() && size > SEGMENT_BYTES.saturating_sub(block.bytes))
        {
            self.prefix
                .try_reserve(1)
                .map_err(|_| HistoryError::Allocation)?;
            let mut entries = Vec::new();
            entries
                .try_reserve(1)
                .map_err(|_| HistoryError::Allocation)?;
            entries.push(row);
            let next = Segment {
                first: length,
                previous: Some(record_digest(
                    &self.block_record(self.prefix.len() + 1, block),
                )),
                bytes: size,
                entries,
            };
            self.prefix
                .push(Arc::new(std::mem::replace(&mut self.current, next)));
        } else {
            self.current
                .entries
                .try_reserve(1)
                .map_err(|_| HistoryError::Allocation)?;
            self.current.entries.push(row);
            self.current.bytes += size;
        }
        self.bytes = required;
        self.length = length;
        self.last_runtime = runtime_sequence.or(self.last_runtime);
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/execution_history.rs"]
mod tests;
