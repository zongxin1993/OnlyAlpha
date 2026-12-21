//! ADR 0158 的纯调度器。时间取自宿主单调时钟，绝不据此判断数据库租约。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const PERIOD: Duration = Duration::from_secs(6);
const SLACK: Duration = Duration::from_secs(1);
const OPERATION: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Finish(usize),
    Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Renew(usize),
    Control(Control),
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScheduleError {
    Busy,
    InvalidSlot,
    Missed,
    Stopped,
}

/// 只描述计时边界，不授予数据库写入权。
#[derive(Debug)]
pub struct Window {
    operation: Operation,
    deadline: Instant,
}

impl Window {
    pub fn operation(&self) -> Operation {
        self.operation
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }
}

pub struct Schedule {
    next: Instant,
    position: usize,
    queue: VecDeque<Control>,
    running: Option<(Instant, Operation)>,
    stopped: bool,
}

impl Schedule {
    /// 槽 0 的首次认领已设置租约，下一次续租固定在第 30 秒。
    pub(super) fn after_first_claim(first: Instant) -> Self {
        Self {
            position: 1,
            ..Self::new(first + PERIOD)
        }
    }

    pub fn new(first: Instant) -> Self {
        Self {
            next: first,
            position: 0,
            queue: VecDeque::with_capacity(3),
            running: None,
            stopped: false,
        }
    }

    pub fn enqueue(&mut self, request: Control) -> Result<(), ScheduleError> {
        if self.stopped {
            return Err(ScheduleError::Stopped);
        }
        if matches!(request, Control::Finish(slot) if slot >= 2) {
            return Err(ScheduleError::InvalidSlot);
        }
        if self.queue.contains(&request) {
            return Err(ScheduleError::Busy);
        }
        self.queue.push_back(request);
        Ok(())
    }

    pub fn next_start(&self) -> Instant {
        self.next
    }

    pub fn begin(&mut self, now: Instant) -> Result<Window, ScheduleError> {
        if self.stopped {
            return Err(ScheduleError::Stopped);
        }
        if self.running.is_some() || now < self.next {
            return Err(ScheduleError::Busy);
        }
        if now.duration_since(self.next) > SLACK {
            self.stopped = true;
            return Err(ScheduleError::Missed);
        }
        let operation = match self.position {
            slot @ 0..=1 => Operation::Renew(slot),
            _ => self
                .queue
                .pop_front()
                .map_or(Operation::Idle, Operation::Control),
        };
        let deadline = now + OPERATION;
        self.running = Some((deadline, operation));
        Ok(Window {
            deadline,
            operation,
        })
    }

    pub fn complete(&mut self, window: Window, at: Instant) -> Result<(), ScheduleError> {
        if self.stopped {
            return Err(ScheduleError::Stopped);
        }
        if self.running != Some((window.deadline, window.operation))
            || at > window.deadline
            || at < window.deadline - OPERATION
        {
            self.stopped = true;
            return Err(ScheduleError::Missed);
        }
        self.running = None;
        self.position = (self.position + 1) % 5;
        self.next += PERIOD;
        Ok(())
    }
}
