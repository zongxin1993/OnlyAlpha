//! 同一封存版本的物理段按目录顺序到达，可能与事件顺序不同。
//! 对整份时间轴核对事实身份，只保留所选区间的行情对象。
use super::{MAX_PHYSICAL_ROWS, PhysicalPartition, SourceProofError as Error};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

pub(super) fn check_segment(partitions: &[PhysicalPartition; 4]) -> Result<(), Error> {
    partitions
        .iter()
        .try_fold(MAX_PHYSICAL_ROWS, |remaining, part| {
            remaining
                .checked_sub(part.rows)
                .ok_or(Error::BudgetExceeded)
        })?;
    Ok(())
}

pub(super) struct HistoryWindow<T> {
    start: i64,
    stride: i64,
    count: usize,
    keep: Range<usize>,
    ids: BTreeMap<usize, String>,
    selected: BTreeMap<usize, T>,
}

impl<T> HistoryWindow<T> {
    pub(super) fn new(
        (start, end, stride): (i64, i64, i64),
        selection: Option<Range<usize>>,
    ) -> Result<Self, Error> {
        let width = i128::from(end) - i128::from(start);
        if stride <= 0 || width <= 0 || width % i128::from(stride) != 0 {
            return Err(Error::Mismatch);
        }
        let count =
            usize::try_from(width / i128::from(stride)).map_err(|_| Error::BudgetExceeded)?;
        let keep = selection.unwrap_or(0..count);
        if keep.is_empty() || keep.end > count {
            return Err(Error::InvalidRequest);
        }
        Ok(Self {
            start,
            stride,
            count,
            keep,
            ids: BTreeMap::new(),
            selected: BTreeMap::new(),
        })
    }

    pub(super) fn count(&self) -> usize {
        self.count
    }

    // event 为收盘时刻。第一根对应 (start, start + stride]，下标从零开始。
    pub(super) fn record(&mut self, event: i64, id: &str, bar: T) -> Result<(), Error> {
        let delta = i128::from(event) - i128::from(self.start);
        let step = i128::from(self.stride);
        if delta <= 0 || delta % step != 0 {
            return Err(Error::Mismatch);
        }
        let index = usize::try_from(delta / step - 1).map_err(|_| Error::Mismatch)?;
        if index >= self.count {
            return Err(Error::Mismatch);
        }
        let std::collections::btree_map::Entry::Vacant(slot) = self.ids.entry(index) else {
            return Err(Error::Mismatch);
        };
        slot.insert(id.to_owned());
        if self.keep.contains(&index) {
            self.selected.insert(index, bar);
        }
        Ok(())
    }

    pub(super) fn finish(self) -> Result<(Vec<String>, Vec<T>), Error> {
        // 已知每个下标均在范围内且互异，数量相同即覆盖整张网格。
        if self.ids.len() != self.count
            || self.ids.values().collect::<BTreeSet<_>>().len() != self.count
        {
            return Err(Error::Mismatch);
        }
        let ids = self
            .ids
            .into_values()
            .skip(self.keep.start)
            .take(self.keep.len())
            .collect();
        Ok((ids, self.selected.into_values().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_segments_share_a_grid_but_not_a_read_budget() {
        let mut parts = [30_000, 1, 0, 0].map(|rows| PhysicalPartition {
            table: String::new(),
            rows,
            digest: String::new(),
        });
        let mut window = HistoryWindow::new((0, 60_000, 1), Some(29_999..30_001)).unwrap();
        // 后半段先到，选区恰好跨越两段。
        for start in [30_000, 0] {
            check_segment(&parts).unwrap();
            for event in start + 1..=start + 30_000 {
                window.record(event, &event.to_string(), event).unwrap();
            }
        }
        assert_eq!(window.selected.len(), 2);
        let (ids, values) = window.finish().unwrap();
        assert_eq!(ids, ["30000", "30001"]);
        assert_eq!(values, [30_000, 30_001]);
        parts[0].rows = MAX_PHYSICAL_ROWS;
        assert_eq!(check_segment(&parts), Err(Error::BudgetExceeded));
        parts[0].rows = usize::MAX;
        assert_eq!(check_segment(&parts), Err(Error::BudgetExceeded));
    }

    #[test]
    fn slice_cannot_hide_missing_duplicate_or_misaligned_evidence() {
        let make = || HistoryWindow::new((-20, 10, 10), Some(1..2)).unwrap();
        let mut missing = make();
        missing.record(0, "b", 2).unwrap();
        assert_eq!(missing.finish(), Err(Error::Mismatch));
        let mut duplicate = make();
        duplicate.record(-10, "a", 1).unwrap();
        duplicate.record(0, "b", 2).unwrap();
        duplicate.record(10, "a", 3).unwrap();
        assert_eq!(duplicate.finish(), Err(Error::Mismatch));
        let mut grid = make();
        grid.record(-10, "a", 1).unwrap();
        for event in [-20, -10, 3, 20] {
            assert_eq!(grid.record(event, "x", 4), Err(Error::Mismatch));
        }
        for range in [0..0, 1..4] {
            assert!(matches!(
                HistoryWindow::<()>::new((-20, 10, 10), Some(range)),
                Err(Error::InvalidRequest)
            ));
        }
    }

    #[test]
    fn full_history_and_cross_midnight_selection_share_the_same_order() {
        let minute = 60_000_000_000;
        let mut full = HistoryWindow::new((-2 * minute, 2 * minute, minute), None).unwrap();
        let mut selected =
            HistoryWindow::new((-2 * minute, 2 * minute, minute), Some(1..3)).unwrap();
        for (index, id) in [(1, "c"), (2, "d"), (-1, "a"), (0, "b")] {
            full.record(index * minute, id, index).unwrap();
            selected.record(index * minute, id, index).unwrap();
        }
        let (ids, values) = full.finish().unwrap();
        assert_eq!(ids, ["a", "b", "c", "d"]);
        assert_eq!(values, [-1, 0, 1, 2]);
        let (ids, values) = selected.finish().unwrap();
        assert_eq!(ids, ["b", "c"]);
        assert_eq!(values, [0, 1]);
    }
}
