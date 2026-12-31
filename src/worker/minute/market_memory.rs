//! 永续四路行情共用的逻辑字节预算。经济输出和回测状态另由所属组件计量。
use super::{Error, OnlyBar, Result, Value};
use crate::memory::{MemoryCharge, MemoryError, MemoryManager, MemoryReservation};

pub(super) const BUDGET: usize = 1 << 30;
const SLOT: usize = size_of::<(String, Value)>();
pub(super) const ROW: usize = 128 * SLOT + 4096;
pub(crate) const BAR_WINDOW: usize = 1440 * (size_of::<OnlyBar>() + ROW);
// 观察和复核游标可各自保留当前页的逐柱 SHA-256 十六进制文本。
const BAR_IDENTITIES: usize = 1440 * (size_of::<String>() + 64);

pub(crate) fn slots_and_text(value: &Value) -> usize {
    SLOT + match value {
        Value::Object(map) => map
            .iter()
            .map(|(key, v)| key.capacity() + slots_and_text(v))
            .sum(),
        Value::Array(items) => {
            (items.capacity() - items.len()) * SLOT
                + items.iter().map(slots_and_text).sum::<usize>()
        }
        Value::String(s) => s.capacity(),
        Value::Number(n) => n.as_str().len(),
        _ => 0,
    }
}

// 两路报价各保存一个身份与原文摘要。资金费保留结算 MARK、费率和时钟，
// 当前两路报价各一页，预读线程最多暂存下一物理页。成交柱共用当前页和下一页；
// 冷读不并行预取，两套成交柱窗口分别由独立游标使用。
pub(super) fn runtime_workspace(count: usize) -> Option<usize> {
    let panel_rows = if count <= 65_536 { count } else { 1440 };
    let sources = count.checked_mul(2 * size_of::<[[u8; 32]; 2]>())?;
    let settlement = count.div_ceil(480).checked_mul(2 * ROW)?;
    let pages = count.div_ceil(1440).checked_mul(256)?;
    let panel = panel_rows.checked_mul(1024)?;
    let quote = 3 * (128 * ROW + (2 << 20));
    [
        sources,
        settlement,
        pages,
        panel,
        quote,
        2 * (BAR_WINDOW + BAR_IDENTITIES),
    ]
    .into_iter()
    .try_fold(0usize, usize::checked_add)
}

// 每个阶段只有一个额度，包含已接收的原件及下一页暂存。宿主作业总预算另行核对。
pub(crate) fn reserve(
    workspace: usize,
    candidate: usize,
) -> std::result::Result<MemoryReservation, MemoryError> {
    MemoryManager::new(BUDGET)?.try_reserve(MemoryCharge {
        workspace,
        candidate,
        transfer: 0,
    })
}

// 冷读的原始报告已按整件预留。解析前按四路原文长度和分页目录预留解码候选，
// 每页 4 个字段、body 的 3 个字段和页槽，另留数组扩容及外层对象。
pub(crate) fn before_decode(
    bytes: usize,
    count: usize,
) -> std::result::Result<MemoryReservation, MemoryError> {
    use onlyalpha_domain::execution_history::ECONOMIC_PAGE_ROWS as WIDTH;
    let quotes = count
        .checked_mul(2)
        .and_then(|n| n.checked_add(count / 480))
        .ok_or(MemoryError::Overflow)?;
    let pages = count.div_ceil(WIDTH) + quotes.div_ceil(WIDTH);
    let slots = pages
        .checked_add(1)
        .and_then(|n| n.checked_mul(9 * SLOT))
        .ok_or(MemoryError::Overflow)?;
    reserve(slots, bytes)
}

fn replay_workspace(count: usize) -> Result<usize> {
    // 日封印复算和同一角色原文的临时字节。
    runtime_workspace(count)
        .and_then(|n| n.checked_add(8 << 20))
        .ok_or(Error::Limit)
}

fn handoff_reservation(count: usize, original: usize) -> Result<MemoryReservation> {
    // 发送后父端仍需原件做独立复算。子端输入与父端原件同时存在，传输临时帧与
    // 子端 Runtime 先后使用工作区。接收端仍按帧实测，不采信请求自报的字节数。
    let copies = original.checked_mul(2).ok_or(Error::Limit)?;
    let workspace = replay_workspace(count)?.max(6 * crate::worker::pipe::INPUT);
    reserve(workspace, copies).map_err(|_| Error::Limit)
}

pub(crate) fn handoff(input: &Value) -> Result<Option<MemoryReservation>> {
    if input["release"]["profile"] != super::MINUTE_USDM_PROFILE {
        return Ok(None);
    }
    let count = super::bar_count(input).ok_or(Error::Invalid)?;
    let original = [
        &input["bars"],
        &input["minute"]["references"],
        &input["minute"]["dataset"]["reference_seals"],
    ]
    .into_iter()
    .map(slots_and_text)
    .try_fold(0usize, usize::checked_add)
    .ok_or(Error::Limit)?;
    handoff_reservation(count, original).map(Some)
}

pub(super) fn market_memory(
    bars: &Value,
    references: &Value,
    count: usize,
    pending: Option<MemoryReservation>,
) -> Result<MemoryReservation> {
    let retained = slots_and_text(bars)
        .checked_add(slots_and_text(references))
        .ok_or(Error::Limit)?;
    let workspace = replay_workspace(count)?;
    if let Some(mut pending) = pending {
        pending
            .resize(MemoryCharge {
                workspace,
                candidate: retained,
                transfer: 0,
            })
            .map_err(|_| Error::Limit)?;
        Ok(pending)
    } else {
        reserve(workspace, retained).map_err(|_| Error::Limit)
    }
}

#[cfg(test)]
#[test]
fn handoff_counts_parent_and_child_before_dispatch() {
    let count = 730 * 1440;
    let original = (BUDGET - replay_workspace(count).unwrap()) / 2;
    assert!(handoff_reservation(count, original).is_ok());
    for bytes in [original + 1, BUDGET / 2, usize::MAX] {
        assert!(matches!(
            handoff_reservation(count, bytes),
            Err(Error::Limit)
        ));
    }
    assert!(handoff(&Value::Null).unwrap().is_none());
}

#[cfg(test)]
#[test]
fn count_source_indices_and_both_cursors_in_one_pool() {
    for count in [usize::MAX, 10_000_000] {
        assert!(matches!(
            market_memory(&Value::Null, &Value::Null, count, None),
            Err(Error::Limit)
        ));
    }
    let two_years = 730 * 1440;
    assert!(before_decode(BUDGET, 1440).is_err());
    assert!(before_decode(0, usize::MAX).is_err());
    let pending = before_decode(512 << 20, two_years).unwrap();
    let active = market_memory(&Value::Null, &Value::Null, two_years, Some(pending)).unwrap();
    let cost = runtime_workspace(two_years).unwrap();
    // 冷读解码的预留应已转换，仍可使用保留索引与游标后的剩余额度。
    assert!(
        active
            .reserve_workspace(BUDGET - cost - (8 << 20) - 2 * SLOT)
            .is_ok()
    );
    assert!(active.reserve_workspace(BUDGET - cost).is_err());
    assert!(
        cost >= 2 * (BAR_WINDOW + BAR_IDENTITIES) + 3 * (128 * ROW + (2 << 20)) + two_years * 128
    );
    assert!(runtime_workspace(usize::MAX).is_none());
    let pool = MemoryManager::new(BUDGET).unwrap();
    let reserved = pool.try_reserve(MemoryCharge::workspace(cost)).unwrap();
    assert!(
        pool.try_reserve(MemoryCharge::workspace(BUDGET - cost + 1))
            .is_err()
    );
    drop(
        pool.try_reserve(MemoryCharge::workspace(BUDGET - cost - 1))
            .unwrap(),
    );
    let headroom = pool
        .try_reserve(MemoryCharge::workspace(BUDGET - cost))
        .unwrap();
    assert_eq!(pool.usage().available_bytes(), 0);
    drop((headroom, reserved));
    assert_eq!(pool.usage().available_bytes(), BUDGET);
}
