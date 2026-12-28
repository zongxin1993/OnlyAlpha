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

// 只从受信宿主读取。计算子进程仍清空环境，不能凭请求或声明长度提高配额。
fn configured_mib(value: Option<&str>) -> Result<Option<usize>, MemoryError> {
    value
        .map(|s| {
            s.parse::<usize>()
                .ok()
                .filter(|v| *v > 0 && v.to_string() == s)
                .and_then(|v| v.checked_mul(1 << 20))
                .filter(|v| *v <= isize::MAX as usize)
                .ok_or(MemoryError::JobBudgetExceeded)
        })
        .transpose()
}

// 每池按需计量，不预分配。默认容量容纳长历史的原件、独立复演与响应。
pub(crate) const DEFAULT_BYTES: usize = if usize::BITS >= 64 {
    (6_u64 << 30) as usize
} else {
    isize::MAX as usize
};

pub(crate) fn logical_limit() -> usize {
    configured_bytes()
        .map(|bytes| bytes.unwrap_or(DEFAULT_BYTES))
        .unwrap_or(1)
}

pub(crate) fn configured_bytes() -> Result<Option<usize>, MemoryError> {
    static VALUE: std::sync::LazyLock<Result<Option<usize>, MemoryError>> =
        std::sync::LazyLock::new(|| match std::env::var("ONLYALPHA_JOB_MEMORY_MIB") {
            Ok(value) => configured_mib(Some(&value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            _ => Err(MemoryError::JobBudgetExceeded),
        });
    *VALUE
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
    fn deployment_memory_uses_exact_positive_mib_and_checked_arithmetic() {
        assert_eq!(configured_mib(None), Ok(None));
        assert_eq!(configured_mib(Some("768")), Ok(Some(768 << 20)));
        for value in [
            "0",
            "-8",
            "+8",
            "08",
            "8.5",
            "16 GiB",
            "18446744073709551615",
        ] {
            assert!(configured_mib(Some(value)).is_err());
        }
    }
    #[test]
    fn history_reserves_both_copies_before_each_segment_and_releases_on_failure() {
        let pool = MemoryManager::new(1024).unwrap();
        let mut held = pool.try_reserve(MemoryCharge::workspace(24)).unwrap();
        held.retain_history(250).unwrap();
        held.retain_history(250).unwrap();
        assert_eq!(pool.usage().available_bytes(), 0);
        assert!(held.retain_history(1).is_err());
        assert!(held.retain_history(usize::MAX).is_err());
        assert_eq!(pool.usage().reserved.workspace, 1024);
        drop(held);
        assert_eq!(pool.usage().available_bytes(), 1024);
    }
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
