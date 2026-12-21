//! 有限现金估值只需要 checkpoint2 的规范 SHA-256。保留增量哈希状态，
//! 不把前一版摘要当成本版输入。完整检查点与冷恢复仍从原件独立生成。
use crate::{Manager, finite::ITEM_LIMITS, model::*};
use onlyalpha_domain::execution_history::{HistoryError, ReceiptIndex};
use onlyalpha_json::{JsonLimits, encode_record_at, encode_string_map_at};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

#[cfg(test)]
std::thread_local! {
    // 新编码的日志项、历史及预留行、完成的完整摘要。
    pub(crate) static WORK: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
    static BINDING_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static RESERVATION_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HISTORY_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static BINDING_ENCODINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn encoding_error() -> Error {
    err("POSITION_CHECKPOINT_ENCODING")
}

#[derive(Clone, Copy, Debug, Default)]
struct Work {
    bytes: usize,
    nodes: usize,
}

impl Work {
    fn add(&mut self, bytes: usize, nodes: usize) -> Result<(), Error> {
        *self = Self {
            bytes: self.bytes.checked_add(bytes).ok_or_else(encoding_error)?,
            nodes: self.nodes.checked_add(nodes).ok_or_else(encoding_error)?,
        };
        Ok(())
    }
}

// 索引行拥有键和签名，拆页和候选分叉只复制其引用。缓存不参与绑定相等性。
#[derive(Clone, Debug)]
struct Binding {
    signature: String,
    encoded: OnceLock<Vec<u8>>,
}

impl PartialEq for Binding {
    fn eq(&self, other: &Self) -> bool {
        self.signature == other.signature
    }
}
impl Eq for Binding {}

#[derive(Clone, Debug, Default)]
pub(crate) struct Bindings(ReceiptIndex<String, Binding, OnceLock<Vec<u8>>>);

impl Bindings {
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn get(&self, key: &str) -> Option<&String> {
        self.0.get(key).map(|row| &row.signature)
    }

    pub(crate) fn bind(&mut self, key: String, signature: String) -> Result<(), HistoryError> {
        self.0.bind(
            key,
            Binding {
                signature,
                encoded: OnceLock::new(),
            },
        )
    }

    pub(crate) fn record(&self) -> Value {
        Value::Object(
            self.0
                .iter()
                .map(|(key, row)| (key.clone(), Value::String(row.signature.clone())))
                .collect(),
        )
    }
}

// 只追加已结束周期。仅满页拥有整页编码，分叉不能改写它的行或把缓存带到另一组行。
const CLOSED_ROWS: usize = 32;
#[derive(Clone, Debug, Default)]
pub(crate) struct ClosedHistory {
    pages: Vec<Arc<ClosedPage>>,
    tail: Vec<Retained<Value>>,
}

#[derive(Debug)]
struct ClosedPage {
    rows: Vec<Retained<Value>>,
    encoded: OnceLock<(Vec<u8>, usize)>,
}

impl ClosedHistory {
    pub(crate) fn push(&mut self, row: Retained<Value>) {
        self.tail.push(row);
        if self.tail.len() == CLOSED_ROWS {
            self.pages.push(Arc::new(ClosedPage {
                rows: std::mem::take(&mut self.tail),
                encoded: OnceLock::new(),
            }));
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.pages.len() * CLOSED_ROWS + self.tail.len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Retained<Value>> {
        self.pages.iter().flat_map(|p| &p.rows).chain(&self.tail)
    }
}

#[cfg(test)]
impl std::ops::Index<usize> for ClosedHistory {
    type Output = Retained<Value>;
    fn index(&self, index: usize) -> &Self::Output {
        self.iter().nth(index).expect("archived position")
    }
}

// 订单号是不可变的排序键。每个候选仅复制被修改的页和行，失效的页不继承旧编码。
#[derive(Default, Clone, Debug)]
pub(crate) struct Reservations {
    pages: Vec<Arc<ReservationPage>>,
    length: usize,
}

#[derive(Default, Debug)]
struct ReservationPage {
    // 仅对这一页原件有效。终态页仍保留全部订单，供正式查询和恢复重算。
    live: OnceLock<bool>,
    conserved: OnceLock<bool>,
    rows: Vec<Retained<Reservation>>,
    encoded: OnceLock<(Vec<u8>, usize)>,
}

impl ReservationPage {
    fn edit(page: &mut Arc<Self>) -> &mut Vec<Retained<Reservation>> {
        if Arc::get_mut(page).is_none() {
            *page = Arc::new(Self {
                rows: page.rows.clone(),
                ..Self::default()
            });
        }
        let page = Arc::get_mut(page).expect("private candidate page");
        page.encoded.take();
        page.live.take();
        page.conserved.take();
        &mut page.rows
    }
}

impl Reservations {
    pub(crate) fn len(&self) -> usize {
        self.length
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &Retained<Reservation>> {
        self.pages.iter().flat_map(|page| &page.rows)
    }

    pub(crate) fn live(&self) -> impl Iterator<Item = &Reservation> {
        use bigdecimal::Zero;
        self.pages
            .iter()
            .filter(|page| {
                *page
                    .live
                    .get_or_init(|| page.rows.iter().any(|r| !r.remaining.is_zero()))
            })
            .flat_map(|page| &page.rows)
            .map(std::ops::Deref::deref)
            .filter(|row| !row.remaining.is_zero())
    }

    pub(crate) fn conserved(&self) -> bool {
        use bigdecimal::Zero;
        self.pages.iter().all(|page| {
            *page.conserved.get_or_init(|| {
                page.rows.iter().all(|r| {
                    &r.remaining + &r.consumed + &r.released == r.quantity
                        && r.remaining >= Decimal::zero()
                })
            })
        })
    }

    fn locate(&self, order: &str) -> (usize, Result<usize, usize>) {
        let page = self
            .pages
            .partition_point(|page| page.rows[0].order.as_str() <= order)
            .saturating_sub(1);
        let offset = self.pages.get(page).map_or(Err(0), |p| {
            p.rows.binary_search_by(|row| row.order.as_str().cmp(order))
        });
        (page, offset)
    }

    pub(crate) fn get(&self, order: &str) -> Option<&Retained<Reservation>> {
        let (page, offset) = self.locate(order);
        let index = offset.ok()?;
        Some(&self.pages[page].rows[index])
    }

    pub(crate) fn get_mut(&mut self, order: &str) -> Option<&mut Retained<Reservation>> {
        let (page, offset) = self.locate(order);
        let index = offset.ok()?;
        Some(&mut ReservationPage::edit(&mut self.pages[page])[index])
    }

    pub(crate) fn insert(&mut self, reservation: Reservation) -> Result<(), Error> {
        const PAGE_ROWS: usize = 32;
        let (page, offset) = self.locate(&reservation.order);
        let index = offset
            .err()
            .ok_or_else(|| err("POSITION_RESERVATION_CONFLICT"))?;
        if self.pages.is_empty() {
            self.pages.push(Arc::default());
        }
        let rows = ReservationPage::edit(&mut self.pages[page]);
        rows.insert(index, Retained::new(reservation));
        if rows.len() > PAGE_ROWS {
            let right = rows.split_off(PAGE_ROWS / 2);
            self.pages.insert(
                page + 1,
                Arc::new(ReservationPage {
                    rows: right,
                    ..ReservationPage::default()
                }),
            );
        }
        self.length += 1;
        Ok(())
    }
}

/// 历史周期和预留的规范表示只属于这一行。修改时即使独占也失效。
#[derive(Clone, Debug)]
pub(crate) struct Retained<T>(Arc<Row<T>>);

#[derive(Debug)]
struct Row<T> {
    value: T,
    encoded: OnceLock<(Vec<u8>, usize)>,
}

impl<T> Retained<T> {
    fn encoded(
        &self,
        limits: &JsonLimits,
        encode: impl FnOnce(&T, &JsonLimits) -> Result<(Vec<u8>, usize), onlyalpha_json::JsonError>,
    ) -> Result<&(Vec<u8>, usize), Error> {
        let cache = &self.0.encoded;
        if cache.get().is_none() {
            let (mut bytes, nodes) = encode(self, limits).map_err(|_| encoding_error())?;
            bytes.insert(0, b',');
            let _ = cache.set((bytes, nodes));
            #[cfg(test)]
            WORK.with(|count| {
                let (commands, rows, digests) = count.get();
                count.set((commands, rows + 1, digests));
            });
        }
        Ok(cache.get().expect("immutable row encoded"))
    }

    pub(crate) fn new(value: T) -> Self {
        Self(Arc::new(Row {
            value,
            encoded: OnceLock::new(),
        }))
    }
}

impl<T> std::ops::Deref for Retained<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0.value
    }
}

impl Retained<Reservation> {
    pub(crate) fn edit(&mut self) -> &mut Reservation {
        if Arc::get_mut(&mut self.0).is_none() {
            *self = Self::new(self.0.value.clone());
        }
        let row = Arc::get_mut(&mut self.0).expect("private candidate row");
        row.encoded.take();
        &mut row.value
    }
}

#[derive(Clone, Debug)]
pub(crate) struct JournalDigest {
    hash: Sha256,
    used: Work,
}

impl JournalDigest {
    pub(crate) fn new(config: &Value) -> Result<Self, Error> {
        let mut out = Self {
            hash: Sha256::new(),
            used: Work::default(),
        };
        out.add(b"{\"config\":", 1)?;
        out.value(config, 1)?;
        out.add(b",\"journal\":[", 1)?;
        Ok(out)
    }

    fn add(&mut self, bytes: &[u8], nodes: usize) -> Result<(), Error> {
        self.used.add(bytes.len(), nodes)?;
        self.hash.update(bytes);
        Ok(())
    }

    fn value(&mut self, value: &Value, depth: usize) -> Result<(), Error> {
        let (bytes, nodes) = encode_record_at(
            value,
            depth,
            &onlyalpha_domain::execution_history::checkpoint_limits(onlyalpha_json::compact_len(
                value,
            )),
        )
        .map_err(|_| encoding_error())?;
        self.add(&bytes, nodes)
    }

    pub(crate) fn append(&mut self, command: &Value, first: bool) -> Result<(), Error> {
        if !first {
            self.add(b",", 0)?;
        }
        self.value(command, 2)?;
        #[cfg(test)]
        WORK.with(|count| {
            let (commands, rows, digests) = count.get();
            count.set((commands + 1, rows, digests));
        });
        Ok(())
    }

    fn bindings(&mut self, index: &Bindings) -> Result<(), Error> {
        // 页内的每个成员带逗号。只有全局首个成员需要用左括号替换逗号。
        let mut out = self.clone();
        for (page, (rows, cache)) in index.0.page_views().enumerate() {
            let count = rows.len();
            if cache.get().is_none() {
                let mut bytes = Vec::new();
                for (offset, (key, row)) in rows.enumerate() {
                    #[cfg(test)]
                    BINDING_VISITS.with(|n| n.set(n.get() + 1));
                    if row.encoded.get().is_none() {
                        let item = std::iter::once((key, &row.signature));
                        match encode_string_map_at(item, 2, &ITEM_LIMITS) {
                            Ok((mut member, _)) => {
                                member.pop();
                                member[0] = b',';
                                let _ = row.encoded.set(member);
                                #[cfg(test)]
                                BINDING_ENCODINGS.with(|n| n.set(n.get() + 1));
                            }
                            // 保留名只允许在非首位，逐个编码字符串，不能把整个索引拼回内存。
                            Err(onlyalpha_json::JsonError::Syntax) if page != 0 || offset != 0 => {
                                let mut member = vec![b','];
                                serde_json::to_writer(&mut member, key)
                                    .map_err(|_| encoding_error())?;
                                member.push(b':');
                                serde_json::to_writer(&mut member, &row.signature)
                                    .map_err(|_| encoding_error())?;
                                bytes
                                    .try_reserve(member.len())
                                    .map_err(|_| encoding_error())?;
                                bytes.extend_from_slice(&member);
                                continue;
                            }
                            Err(_) => return Err(encoding_error()),
                        }
                    }
                    let member = row.encoded.get().expect("immutable binding encoded");
                    bytes
                        .try_reserve(member.len())
                        .map_err(|_| encoding_error())?;
                    bytes.extend_from_slice(member);
                }
                let _ = cache.set(bytes);
            }
            let bytes = cache.get().expect("immutable page encoded");
            if page == 0 {
                out.add(b"{", 0)?;
                out.add(&bytes[1..], count)?;
            } else {
                out.add(bytes, count)?;
            }
        }
        out.add(if index.0.is_empty() { b"{}" } else { b"}" }, 1)?;
        *self = out;
        Ok(())
    }

    fn history(&mut self, history: &ClosedHistory) -> Result<(), Error> {
        self.add(b"[", 1)?;
        for (index, page) in history.pages.iter().enumerate() {
            if page.encoded.get().is_none() {
                let mut work = Work::default();
                let mut bytes = Vec::new();
                for (offset, row) in page.rows.iter().enumerate() {
                    #[cfg(test)]
                    HISTORY_VISITS.with(|n| n.set(n.get() + 1));
                    let (part, nodes) =
                        row.encoded(&ITEM_LIMITS, |v, l| encode_record_at(v, 3, l))?;
                    let part = &part[usize::from(index == 0 && offset == 0)..];
                    work.add(part.len(), *nodes)?;
                    bytes
                        .try_reserve(part.len())
                        .map_err(|_| encoding_error())?;
                    bytes.extend_from_slice(part);
                }
                let _ = page.encoded.set((bytes, work.nodes));
            }
            let (bytes, nodes) = page.encoded.get().expect("closed page encoded");
            self.add(bytes, *nodes)?;
        }
        for (index, row) in history.tail.iter().enumerate() {
            #[cfg(test)]
            HISTORY_VISITS.with(|n| n.set(n.get() + 1));
            let (bytes, nodes) = row.encoded(&ITEM_LIMITS, |v, l| encode_record_at(v, 3, l))?;
            self.add(
                &bytes[usize::from(history.pages.is_empty() && index == 0)..],
                *nodes,
            )?;
        }
        self.add(b"]", 0)
    }

    fn reservations(&mut self, state: &State) -> Result<(), Error> {
        self.add(b"[", 1)?;
        for (index, page) in state.reservations.pages.iter().enumerate() {
            if page.encoded.get().is_none() {
                let mut work = Work::default();
                let mut bytes = Vec::new();
                for (offset, row) in page.rows.iter().enumerate() {
                    #[cfg(test)]
                    RESERVATION_VISITS.with(|n| n.set(n.get() + 1));
                    let (part, nodes) =
                        row.encoded(&ITEM_LIMITS, |r, l| encode_record_at(&r.record(), 3, l))?;
                    // 页首始终带分隔符，前插或拆页后仍按全局顺序扣费。
                    work.add(part.len() - usize::from(index == 0 && offset == 0), *nodes)?;
                    bytes
                        .try_reserve(part.len())
                        .map_err(|_| encoding_error())?;
                    bytes.extend_from_slice(part);
                }
                let _ = page.encoded.set((bytes, work.nodes));
            }
            let (bytes, nodes) = page.encoded.get().expect("reservation page encoded");
            self.add(&bytes[usize::from(index == 0)..], *nodes)?;
        }
        self.add(b"]", 0)
    }

    pub(crate) fn finish(&mut self, owner: &Manager) -> Result<String, Error> {
        // 根对象的四个键和状态字段名都是固定的 ASCII，键不计节点。
        self.add(b"],\"schema_version\":2,\"state\":{", 2)?;
        let state = owner.state_fields();
        let fields = state.as_object().ok_or_else(encoding_error)?;
        if fields.len() > ITEM_LIMITS.max_object_members {
            return Err(encoding_error());
        }
        for (index, (key, value)) in fields
            .iter()
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .enumerate()
        {
            if index != 0 {
                self.add(b",", 0)?;
            }
            self.add(
                &onlyalpha_json::compact_bytes(&Value::String(key.clone())),
                0,
            )?;
            self.add(b":", 0)?;
            match key.as_str() {
                "commands" => self.bindings(&owner.state.commands)?,
                "receipts" => self.bindings(&owner.state.receipts)?,
                "history" => self.history(&owner.state.history)?,
                "reservations" => self.reservations(&owner.state)?,
                _ => self.value(value, 2)?,
            }
        }
        self.add(b"}}", 0)?;
        #[cfg(test)]
        WORK.with(|count| {
            let (commands, rows, digests) = count.get();
            count.set((commands, rows, digests + 1));
        });
        Ok(digest_hex(&self.hash.clone().finalize()))
    }
}

#[cfg(test)]
#[path = "tests/checkpoint_digest.rs"]
mod tests;
