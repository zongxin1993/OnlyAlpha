//! 控制宿主共享的逻辑字节预算。此处不保存作业和交易数据。

mod budget;
mod reservation;
mod usage;

pub(crate) use budget::MemoryBudget;
pub(crate) use reservation::MemoryReservation;
use std::sync::{Arc, Mutex};
pub(crate) use usage::{MemoryCharge, MemoryUsage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryError {
    Overflow,
    JobBudgetExceeded,
    CapacityUnavailable,
}

#[derive(Clone)]
pub(crate) struct MemoryManager(Arc<Mutex<MemoryUsage>>);

impl MemoryManager {
    pub(crate) fn new(limit_bytes: usize) -> Result<Self, MemoryError> {
        if limit_bytes == 0 {
            return Err(MemoryError::JobBudgetExceeded);
        }
        Ok(Self(Arc::new(Mutex::new(MemoryUsage {
            limit_bytes,
            ..MemoryUsage::default()
        }))))
    }

    pub(crate) fn usage(&self) -> MemoryUsage {
        *self.0.lock().expect("内存预留计数失效")
    }

    pub(crate) fn try_reserve(
        &self,
        charge: MemoryCharge,
    ) -> Result<MemoryReservation, MemoryError> {
        MemoryReservation::new(self.clone(), charge)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_reservations_respect_limit_and_last_owner_releases_once() {
        let pool = MemoryManager::new(10).unwrap();
        let barrier = Barrier::new(3);
        std::thread::scope(|scope| {
            let reserve = || {
                barrier.wait();
                pool.try_reserve(MemoryCharge::workspace(6))
            };
            let left = scope.spawn(reserve);
            let right = scope.spawn(reserve);
            barrier.wait();
            let guard = match (left.join().unwrap(), right.join().unwrap()) {
                (Ok(one), Err(MemoryError::CapacityUnavailable))
                | (Err(MemoryError::CapacityUnavailable), Ok(one)) => Arc::new(one),
                _ => panic!("两份预留总量超过宿主额度，只能有一份成功"),
            };
            let reader = guard.clone();
            drop(guard);
            assert_eq!(pool.usage().available_bytes(), 4);
            drop(reader);
        });
        let usage = pool.usage();
        assert_eq!(usage.available_bytes(), 10);
        assert_eq!(usage.peak_bytes, 6);
    }

    #[test]
    fn resize_is_atomic_on_capacity_and_arithmetic_errors() {
        let pool = MemoryManager::new(12).unwrap();
        let other = pool.try_reserve(MemoryCharge::workspace(2)).unwrap();
        let mut guard = pool.try_reserve(MemoryCharge::workspace(5)).unwrap();
        let current = MemoryCharge {
            workspace: 4,
            transfer: 3,
            candidate: 3,
        };
        guard.resize(current).unwrap();
        let before = pool.usage();
        assert_eq!(
            before.reserved,
            MemoryCharge {
                workspace: 6,
                ..current
            }
        );
        assert_eq!(
            guard.grow_candidate(1),
            Err(MemoryError::CapacityUnavailable)
        );
        assert_eq!(guard.grow_candidate(usize::MAX), Err(MemoryError::Overflow));
        assert_eq!(pool.usage(), before);
        drop(other);
        guard.grow_candidate(2).unwrap();
        assert_eq!(pool.usage().reserved.candidate, 5);
        drop(guard);
        assert_eq!(pool.usage().reserved, MemoryCharge::default());
    }
}
