use super::MemoryError;

/// 仅统计各阶段同时持有的逻辑数据。临时副本单独计费，共享同一预留不重复计费。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MemoryCharge {
    pub(crate) workspace: usize,
    pub(crate) transfer: usize,
    pub(crate) candidate: usize,
}

impl MemoryCharge {
    pub(crate) fn workspace(bytes: usize) -> Self {
        Self {
            workspace: bytes,
            ..Self::default()
        }
    }

    pub(crate) fn total(self) -> Result<usize, MemoryError> {
        self.workspace
            .checked_add(self.transfer)
            .and_then(|v| v.checked_add(self.candidate))
            .ok_or(MemoryError::Overflow)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MemoryUsage {
    pub(crate) limit_bytes: usize,
    pub(crate) reserved: MemoryCharge,
    pub(crate) peak_bytes: usize,
}

impl MemoryUsage {
    pub(crate) fn available_bytes(self) -> usize {
        self.limit_bytes - self.reserved.total().expect("已核对预留总量")
    }

    pub(super) fn replace(
        &mut self,
        old: MemoryCharge,
        next: MemoryCharge,
    ) -> Result<(), MemoryError> {
        let available = self.available_bytes() + old.total()?;
        let requested = next.total()?;
        if requested > available {
            return Err(MemoryError::CapacityUnavailable);
        }
        // 旧额度来自唯一持有者，总量检查完成后各分类均可表示。
        self.reserved = MemoryCharge {
            workspace: self.reserved.workspace - old.workspace + next.workspace,
            transfer: self.reserved.transfer - old.transfer + next.transfer,
            candidate: self.reserved.candidate - old.candidate + next.candidate,
        };
        self.peak_bytes = self
            .peak_bytes
            .max(self.limit_bytes - (available - requested));
        Ok(())
    }
}
