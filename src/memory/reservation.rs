use super::{MemoryCharge, MemoryError, MemoryManager};

#[must_use = "预留必须随数据或仍在执行的监督任务一起持有"]
pub(crate) struct MemoryReservation {
    manager: MemoryManager,
    charge: MemoryCharge,
}

impl MemoryReservation {
    pub(super) fn new(manager: MemoryManager, charge: MemoryCharge) -> Result<Self, MemoryError> {
        manager
            .0
            .lock()
            .expect("内存预留计数失效")
            .replace(MemoryCharge::default(), charge)?;
        Ok(Self { manager, charge })
    }

    pub(crate) fn resize(&mut self, next: MemoryCharge) -> Result<(), MemoryError> {
        self.manager
            .0
            .lock()
            .expect("内存预留计数失效")
            .replace(self.charge, next)?;
        self.charge = next;
        Ok(())
    }

    pub(crate) fn capacity(&self) -> usize {
        self.manager.usage().limit_bytes
    }

    /// 与当前预留共用同一额度，临时工作区随使用者独立归还。
    pub(crate) fn reserve_workspace(&self, bytes: usize) -> Result<Self, MemoryError> {
        self.manager.try_reserve(MemoryCharge::workspace(bytes))
    }

    pub(crate) fn retain_history(
        &mut self,
        bytes: usize,
    ) -> Result<(), crate::admission::AdmissionError> {
        use crate::admission::AdmissionError::InputBudgetExceeded;
        // 原件与装配副本同时存在，增长失败时原预留保持不变。
        let workspace = bytes
            .checked_mul(2)
            .and_then(|n| n.checked_add(self.charge.workspace))
            .ok_or(InputBudgetExceeded)?;
        self.resize(MemoryCharge {
            workspace,
            ..self.charge
        })
        .map_err(|_| InputBudgetExceeded)
    }

    pub(crate) fn grow_candidate(&mut self, bytes: usize) -> Result<(), MemoryError> {
        let candidate = self
            .charge
            .candidate
            .checked_add(bytes)
            .ok_or(MemoryError::Overflow)?;
        self.resize(MemoryCharge {
            candidate,
            ..self.charge
        })
    }
}

impl Drop for MemoryReservation {
    fn drop(&mut self) {
        self.resize(MemoryCharge::default())
            .expect("只归还当前持有的预留");
    }
}
