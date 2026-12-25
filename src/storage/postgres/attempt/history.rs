//! 接管只使用锁内查回的原尝试。失败原因与写入方共用，时间只比较数据库原值。
use super::{CommandId, RunCommandKind};
use std::time::{Duration, SystemTime};

pub(crate) const MAX_ATTEMPTS: i32 = 3;
pub(super) const EXPIRED: (&str, &str, &str) = ("OPERATIONAL", "LEASE_EXPIRED", "租约已过期");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    Start,
    Process,
    Handshake,
    Protocol,
    Execution,
}

impl Failure {
    pub(super) fn for_job(
        self,
        kind: RunCommandKind,
    ) -> (&'static str, &'static str, &'static str) {
        if matches!((self, kind), (Self::Execution, RunCommandKind::Backtest)) {
            (
                "EXECUTION",
                "BACKTEST_EXECUTION_REJECTED",
                "回测执行未通过确定性校验",
            )
        } else {
            self.reason()
        }
    }

    pub(crate) fn reason(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Start => ("OPERATIONAL", "WORKER_START_FAILED", "无法启动计算进程"),
            Self::Process => ("OPERATIONAL", "WORKER_PROCESS_LOST", "计算进程异常退出"),
            Self::Handshake => (
                "OPERATIONAL",
                "WORKER_HANDSHAKE_REJECTED",
                "计算进程身份未通过核验",
            ),
            Self::Protocol => (
                "EXECUTION",
                "WORKER_PROTOCOL_REJECTED",
                "计算结果或传输协议不符合冻结要求",
            ),
            Self::Execution => (
                "EXECUTION",
                "RESEARCH_EXECUTION_REJECTED",
                "研究执行未通过确定性校验",
            ),
        }
    }
}

pub(crate) fn retryable(code: &str) -> bool {
    retry_reason(code).is_some()
}

fn retry_reason(code: &str) -> Option<(&'static str, &'static str, &'static str)> {
    [Failure::Start, Failure::Process]
        .into_iter()
        .map(Failure::reason)
        .find(|reason| reason.1 == code)
}

/// 只在原进程已确认结束、未发布且仍持权时使用。调用方必须以事务回执报告结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stopped {
    Cancelled,
    Failed(Failure),
}

impl Stopped {
    pub(super) fn resolve(self, locked_state: &str) -> Option<Self> {
        match (locked_state, self) {
            ("CANCEL_REQUESTED", _) => Some(Self::Cancelled),
            ("RUNNING", Self::Failed(_)) => Some(self),
            _ => None,
        }
    }

    pub(crate) fn finishes_run(self, tries: i32) -> bool {
        match self {
            Self::Cancelled => true,
            Self::Failed(failure) => tries >= MAX_ATTEMPTS || !retryable(failure.reason().1),
        }
    }
}

/// 原 Attempt 的数据库时刻。只能比较已读出的行，不能据宿主时钟判定执行权。
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(super) struct Lease {
    pub claimed: SystemTime,
    pub heartbeat: SystemTime,
    pub expires: SystemTime,
}

impl Lease {
    pub(super) const TERM: Duration = Duration::from_secs(120);

    fn valid(self) -> bool {
        self.heartbeat >= self.claimed
            && self.heartbeat.checked_add(Self::TERM) == Some(self.expires)
    }

    pub(super) fn initial(self) -> bool {
        self.valid() && self.heartbeat == self.claimed
    }

    pub(super) fn renewed_by(self, next: Self) -> bool {
        self.valid()
            && next.valid()
            && next.claimed == self.claimed
            && advances_heartbeat(self.heartbeat, next.heartbeat, self.expires)
    }

    fn valid_end(self, state: &str, finished: Option<SystemTime>) -> bool {
        match (state, finished) {
            ("ACTIVE", None) => true,
            ("EXPIRED", Some(at)) => at >= self.expires,
            ("FAILED" | "CANCELLED" | "SUCCEEDED", Some(at)) => {
                (self.heartbeat..self.expires).contains(&at)
            }
            _ => false,
        }
    }
}

/// 行锁路径读取 PostgreSQL 时间，来源历史复核读取规范化纳秒。只比较同一时钟的值。
pub(crate) fn advances_heartbeat<T: Ord>(previous: T, current: T, expires: T) -> bool {
    previous < current && current < expires
}

/// 锁内原行与最近一次已确认的写入必须完全相同。该值本身不授予执行权。
#[derive(Clone, Eq, PartialEq)]
pub(super) struct Active {
    pub id: CommandId,
    pub worker: String,
    pub number: i32,
    pub fence: i64,
    pub lease: Lease,
}

impl Active {
    pub(super) fn matches_locked(&self, locked: Option<&Self>) -> bool {
        locked == Some(self) && self.lease.valid()
    }
}

pub(super) struct Record<'a> {
    pub number: i32,
    pub fence: i64,
    pub lease: Lease,
    pub finished: Option<SystemTime>,
    pub state: &'a str,
    pub phase: Option<&'a str>,
    pub code: Option<&'a str>,
    pub detail: Option<&'a str>,
}

impl Record<'_> {
    /// 成功只能是已发布序列的末项，不能作为重新认领的前缀。
    pub(super) fn valid(
        &self,
        kind: RunCommandKind,
        run_state: &str,
        total: i32,
        previous: Option<&Self>,
    ) -> bool {
        if !(1..=MAX_ATTEMPTS).contains(&total)
            || !(1..=total).contains(&self.number)
            || self.number - 1 != previous.map_or(0, |p| p.number)
            || self.fence <= previous.map_or(0, |p| p.fence)
            || (kind == RunCommandKind::Research && self.fence != i64::from(self.number))
            || previous.is_some_and(|p| p.finished.is_none_or(|end| end > self.lease.claimed))
            || !self.lease.valid()
            || !self.lease.valid_end(self.state, self.finished)
        {
            return false;
        }
        let last = self.number == total;
        if last && run_state == "FAILED" && self.state == "EXPIRED" && total != MAX_ATTEMPTS {
            return false;
        }
        let reason = match (self.state, self.code) {
            ("ACTIVE", None) if last && matches!(run_state, "RUNNING" | "CANCEL_REQUESTED") => None,
            ("CANCELLED", None) if last && run_state == "CANCELLED" => None,
            ("SUCCEEDED", None) if last && run_state == "COMPLETED" => None,
            ("EXPIRED", Some(code)) if code == EXPIRED.1 => Some(EXPIRED),
            ("FAILED", Some(code)) if last && run_state == "FAILED" => {
                let reason = [
                    Failure::Start,
                    Failure::Process,
                    Failure::Handshake,
                    Failure::Protocol,
                    Failure::Execution,
                ]
                .into_iter()
                .map(|f| f.for_job(kind))
                .find(|r| r.1 == code);
                if reason.is_none() || (total < MAX_ATTEMPTS && retryable(code)) {
                    return false;
                }
                reason
            }
            ("FAILED", Some(code)) => match retry_reason(code) {
                Some(reason) => Some(reason),
                None => return false,
            },
            _ => return false,
        };
        let phase = match kind {
            RunCommandKind::Research => reason.map(|r| r.0),
            RunCommandKind::Backtest => None,
        };
        self.phase == phase && self.detail == reason.map(|r| r.2)
    }
}
