//! 额度随待认领输入、监督任务和结果交接，不能用于认领或派发。

use super::pipe;
use crate::{
    admission::{CommandId, RunCommandKind},
    market_source::{MAX_CATALOG_BYTES, MAX_PHYSICAL_BYTES},
    memory::{MemoryBudget, MemoryCharge, MemoryError, MemoryManager, MemoryReservation},
    research_dataset,
    storage::attempt::Claim,
};
use onlyalpha_json::Value;
use std::sync::{Arc, Mutex};

// 使用原读者和传输协议的边界。准备期研究原件会重读比对，现货工件会克隆后独立校验。
// 这是宿主集中管理的逻辑容量，不限制经济历史条数，也不估算分配器开销。
fn budget(kind: RunCommandKind) -> MemoryBudget {
    let (rows, original, input, frame, candidate) = match kind {
        RunCommandKind::Research => (
            research_dataset::MAX_ROWS,
            research_dataset::LIMIT,
            pipe::RESEARCH_INPUT,
            pipe::RESEARCH_INPUT,
            3 * pipe::RESEARCH_OUTPUT,
        ),
        RunCommandKind::Backtest => {
            let parts = pipe::PARTS.iter().map(|(_, limit)| *limit).sum::<usize>();
            (
                super::minute::MAX_ROWS,
                parts,
                parts,
                pipe::DOCUMENT + pipe::SPOT_HEADER,
                pipe::SPOT_CHUNK,
            )
        }
    };
    let preparation = MAX_PHYSICAL_BYTES + MAX_CATALOG_BYTES + 2 * original;
    // 父端额外保留绑定和五列研究轴。现货轴只需 null，按冻结区间复原。
    let frozen = crate::storage::attempt::BINDING_LIMIT
        + match kind {
            RunCommandKind::Research => research_dataset::LIMIT,
            RunCommandKind::Backtest => 4,
        };
    let retained_bytes = 2 * input + frozen;
    let transfer_bytes = transfer(frame);
    let execution = retained_bytes + transfer_bytes + candidate;
    MemoryBudget {
        rows,
        retained_bytes,
        transfer_bytes,
        allocation_bytes: preparation.max(execution),
    }
}

// 握手时父端读帧、解析、重新编码，子端仍持有描述及发送缓冲。
// 输入交接预留父端规范字节、子端原帧与复核编码，解析后的业务输入计入工作区。
fn transfer(frame: usize) -> usize {
    5 * pipe::DESCRIPTOR + 3 * frame
}

pub(super) fn manager() -> MemoryManager {
    MemoryManager::new(crate::memory::logical_limit()).expect("宿主额度非零")
}

pub(crate) fn history_memory() -> Result<MemoryReservation, crate::admission::AdmissionError> {
    static READERS: std::sync::LazyLock<MemoryManager> = std::sync::LazyLock::new(manager);
    READERS
        .try_reserve(MemoryCharge::workspace(
            MAX_PHYSICAL_BYTES + MAX_CATALOG_BYTES,
        ))
        .map_err(|_| crate::admission::AdmissionError::InputBudgetExceeded)
}

pub(super) struct JobMemory {
    run: CommandId,
    kind: RunCommandKind,
    pub(super) reservation: MemoryReservation,
}

impl JobMemory {
    pub(super) fn prepare(
        pool: &MemoryManager,
        run: &CommandId,
        kind: RunCommandKind,
    ) -> Result<Self, MemoryError> {
        crate::memory::configured_bytes()?;
        let reservation =
            pool.try_reserve(MemoryCharge::workspace(budget(kind).allocation_bytes))?;
        Ok(Self {
            run: run.clone(),
            kind,
            reservation,
        })
    }

    /// 原件读取和准备复核已结束，此后按实际输入和传输时可能同时存活的副本保留。
    pub(super) fn loaded(
        &mut self,
        input: &Value,
        objects: Option<&[Vec<u8>; 4]>,
        frozen_bytes: usize,
    ) -> Result<(), MemoryError> {
        let invalid = MemoryError::JobBudgetExceeded;
        let minute = self.kind == RunCommandKind::Backtest && super::minute::selected(input);
        let (key, document, originals, frame, candidate) = match (self.kind, objects) {
            (RunCommandKind::Research, None) => {
                onlyalpha_json::validate_record(input).map_err(|_| invalid)?;
                let size = onlyalpha_json::measure(input, pipe::RESEARCH_INPUT - 1024)
                    .map_err(|_| invalid)?;
                (
                    "rows",
                    size,
                    0,
                    pipe::RESEARCH_INPUT,
                    3 * pipe::RESEARCH_OUTPUT,
                )
            }
            (RunCommandKind::Backtest, Some(parts)) => {
                let size = if minute {
                    onlyalpha_json::compact_len(input)
                } else {
                    onlyalpha_json::measure(input, pipe::DOCUMENT).map_err(|_| invalid)?
                };
                let mut originals = 0usize;
                for (part, (_, limit)) in parts.iter().zip(pipe::PARTS) {
                    if part.is_empty() || part.len() > limit {
                        return Err(invalid);
                    }
                    originals = originals
                        .checked_add(part.len())
                        .ok_or(MemoryError::Overflow)?;
                }
                (
                    "bars",
                    size,
                    originals,
                    size.min(pipe::DOCUMENT) + pipe::SPOT_HEADER,
                    pipe::SPOT_CHUNK,
                )
            }
            _ => return Err(invalid),
        };
        let rows = if minute {
            super::minute::bar_count(input).ok_or(invalid)?
        } else {
            input[key].as_array().ok_or(invalid)?.len()
        };
        // 每个分量已按固定协议上界检查，父端保留输入用于独立复算。
        let charge = MemoryCharge {
            workspace: document
                .checked_add(originals)
                .and_then(|v| v.checked_mul(2))
                .and_then(|v| v.checked_add(frozen_bytes))
                .ok_or(MemoryError::Overflow)?,
            transfer: transfer(frame),
            candidate,
        };
        let mut bound = budget(self.kind);
        if minute {
            // 固定帧与行的有效域仍由传输契约核对，按实际正文共享宿主额度。
            let capacity = self.reservation.capacity();
            bound.retained_bytes = capacity;
            bound.allocation_bytes = capacity;
        }
        bound.check_input(rows, charge)?;
        self.reservation.resize(charge)
    }

    pub(super) fn bind(self, claim: &Claim) -> Result<Arc<AttemptMemory>, &'static str> {
        if claim.run_id() != &self.run || claim.kind() != self.kind {
            return Err("原作业与预留资源不匹配。");
        }
        Ok(Arc::new(AttemptMemory {
            run: self.run,
            kind: self.kind,
            attempt: claim.attempt_id().clone(),
            fence: claim.fence(),
            reservation: Mutex::new(self.reservation),
        }))
    }
}

pub(super) struct AttemptMemory {
    run: CommandId,
    kind: RunCommandKind,
    attempt: CommandId,
    fence: i64,
    reservation: Mutex<MemoryReservation>,
}

impl AttemptMemory {
    /// 在回收、复核汇合后按实际仍持有的对象换账。失败时保留原额度。
    pub(super) fn publication(
        &self,
        candidate: usize,
        transfer: usize,
        workspace: usize,
    ) -> Result<(), MemoryError> {
        self.reservation
            .lock()
            .expect("原尝试仍持有预留")
            .resize(MemoryCharge {
                candidate,
                transfer,
                workspace,
            })
    }

    pub(super) fn matches(&self, claim: &Claim) -> bool {
        &self.run == claim.run_id()
            && self.kind == claim.kind()
            && &self.attempt == claim.attempt_id()
            && self.fence == claim.fence()
    }

    pub(super) fn charge_block(&self, bytes: usize) -> std::io::Result<()> {
        // 子端发送缓冲已经计入固定预留。父端只为独立复算产生的新块扩容。
        self.reservation
            .lock()
            .expect("原尝试仍持有预留")
            .grow_candidate(bytes)
            .map_err(|_| std::io::ErrorKind::OutOfMemory.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyalpha_json::json;

    fn run() -> CommandId {
        CommandId::parse("0458000f-9248-4bfd-8bfb-96e2c7e9dc36").unwrap()
    }

    #[test]
    fn pending_input_holds_capacity_and_pressure_releases_without_a_claim() {
        let kind = RunCommandKind::Research;
        let limit = budget(kind).allocation_bytes;
        let pool = MemoryManager::new(limit).unwrap();
        let mut job = JobMemory::prepare(&pool, &run(), kind).unwrap();
        assert!(matches!(
            JobMemory::prepare(&pool, &run(), kind),
            Err(MemoryError::CapacityUnavailable)
        ));
        let record = json!({"rows":[[1,"10.00"]]});
        assert_eq!(
            job.loaded(&record, None, usize::MAX),
            Err(MemoryError::Overflow)
        );
        assert_eq!(
            job.loaded(&record, None, budget(kind).retained_bytes),
            Err(MemoryError::JobBudgetExceeded)
        );
        job.loaded(&record, None, 57).unwrap();
        let held = pool.usage().reserved;
        assert_eq!(
            held.workspace,
            2 * onlyalpha_json::compact_len(&record) + 57
        );
        assert!(held.workspace > 0 && held.transfer > 0);
        assert!(held.total().unwrap() < limit);
        assert!(matches!(
            JobMemory::prepare(&pool, &run(), kind),
            Err(MemoryError::CapacityUnavailable)
        ));
        drop(job);
        assert_eq!(pool.usage().available_bytes(), limit);
        assert!(JobMemory::prepare(&pool, &run(), kind).is_ok());
    }

    #[test]
    fn failed_input_does_not_retain_the_preparation_envelope() {
        let pool = manager();
        let mut job = JobMemory::prepare(&pool, &run(), RunCommandKind::Backtest).unwrap();
        let objects = std::array::from_fn(|_| vec![1]);
        assert!(job.loaded(&json!({"bars":[]}), Some(&objects), 19).is_err());
        drop(job);
        assert_eq!(pool.usage().reserved, MemoryCharge::default());
    }

    #[test]
    fn candidate_and_supervision_hold_one_charge_until_both_release() {
        let pool = MemoryManager::new(crate::memory::DEFAULT_BYTES).unwrap();
        let kind = RunCommandKind::Backtest;
        let mut job = JobMemory::prepare(&pool, &run(), kind).unwrap();
        let parts = std::array::from_fn(|_| vec![1, 2, 3]);
        job.loaded(&json!({"bars":[1]}), Some(&parts), 19).unwrap();
        let supervisor = Arc::new(AttemptMemory {
            run: job.run,
            kind,
            attempt: CommandId::parse("bfdf01c6-5024-4df4-a6a8-bd4fc0c7a14c").unwrap(),
            fence: 1,
            reservation: Mutex::new(job.reservation),
        });
        let candidate = supervisor.clone();
        assert_eq!(pool.usage().reserved.candidate, pipe::SPOT_CHUNK);
        candidate.charge_block(pipe::SPOT_CHUNK).unwrap();
        let held = pool.usage();
        assert_eq!(held.reserved.candidate, 2 * pipe::SPOT_CHUNK);
        assert_eq!(
            candidate
                .charge_block(held.available_bytes() + 1)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::OutOfMemory
        );
        drop(supervisor);
        assert_eq!(pool.usage(), held);
        // 进程与复核均已结束，输入不再占用额度。仍持有全部候选和写库工作区。
        #[cfg(target_pointer_width = "64")]
        {
            let actual = 1_682_173_136;
            candidate
                .publication(actual, pipe::SPOT_CHUNK, actual + (384 << 20))
                .unwrap();
            candidate.publication(actual, 4 << 20, 2 << 20).unwrap();
            assert_eq!(pool.usage().reserved.candidate, actual);
        }
        candidate.publication(103, 97, 17).unwrap();
        assert_eq!(
            pool.usage().reserved,
            MemoryCharge {
                workspace: 17,
                candidate: 103,
                transfer: 97,
            }
        );
        let previous = pool.usage();
        assert_eq!(
            candidate.publication(103, usize::MAX, 17),
            Err(MemoryError::Overflow)
        );
        assert_eq!(pool.usage(), previous);
        drop(candidate);
        assert_eq!(pool.usage().reserved, MemoryCharge::default());
    }
}
