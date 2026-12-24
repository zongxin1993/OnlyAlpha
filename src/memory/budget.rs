use super::{MemoryCharge, MemoryError};

/// 读者各自检查原件。这里在交接时复核同一作业全部输入及同时存活的副本。
#[derive(Clone, Copy)]
pub(crate) struct MemoryBudget {
    pub(crate) rows: usize,
    pub(crate) transfer_bytes: usize,
    pub(crate) retained_bytes: usize,
    pub(crate) allocation_bytes: usize,
}

impl MemoryBudget {
    pub(crate) fn check_input(self, rows: usize, charge: MemoryCharge) -> Result<(), MemoryError> {
        let total = charge.total()?;
        if rows == 0
            || rows > self.rows
            || charge.transfer > self.transfer_bytes
            || charge.workspace > self.retained_bytes
            || total > self.allocation_bytes
        {
            return Err(MemoryError::JobBudgetExceeded);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn input_counts_rows_and_all_simultaneous_buffers() {
        let budget = MemoryBudget {
            rows: 2,
            retained_bytes: 6,
            transfer_bytes: 5,
            allocation_bytes: 10,
        };
        let ok = MemoryCharge {
            workspace: 6,
            transfer: 4,
            candidate: 0,
        };
        assert_eq!(budget.check_input(2, ok), Ok(()));
        for (rows, charge) in [
            (0, ok),
            (3, ok),
            (1, MemoryCharge::workspace(7)),
            (
                1,
                MemoryCharge {
                    workspace: 1,
                    transfer: 6,
                    ..ok
                },
            ),
            (1, MemoryCharge { transfer: 5, ..ok }),
        ] {
            assert_eq!(
                budget.check_input(rows, charge),
                Err(MemoryError::JobBudgetExceeded)
            );
        }
    }
}
