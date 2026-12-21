//! 监督者与控制端共用同一份一次性许可。排队时仍归原进程，不能转交给复用槽位的进程。
use crate::worker::schedule::{Control, Schedule, ScheduleError};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::oneshot;

pub(crate) struct Dispatch {
    end: Instant,
    sender: Mutex<Option<oneshot::Sender<Instant>>>,
}

impl Dispatch {
    pub(crate) fn new(end: Instant) -> (Arc<Self>, oneshot::Receiver<Instant>) {
        let (sender, receiver) = oneshot::channel();
        let permit = Self {
            end,
            sender: Mutex::new(Some(sender)),
        };
        (Arc::new(permit), receiver)
    }

    pub(crate) fn revoke(&self) {
        self.sender.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// 取消占用普通控制位期间，握手与回收都可能已到达。即使取消被拒或针对
    /// 另一槽，也不能把失效的派发排到原槽收尾之后。重新排队本身不发许可。
    pub(crate) fn requeue_after_command(
        ready: &mut Option<(usize, Arc<Self>)>,
        schedule: &mut Schedule,
        awaiting: impl FnOnce(usize) -> bool,
    ) -> Result<(), ScheduleError> {
        if let Some((_, permit)) = ready.take_if(|(index, _)| !awaiting(*index)) {
            permit.revoke();
        } else if ready.is_some() {
            schedule.enqueue(Control::Command)?;
        }
        Ok(())
    }

    /// 只串行化一次交付与撤销。查询执行权、等待接收和管道写入均在锁外。
    pub(crate) fn grant(&self, until: Instant) -> bool {
        let mut sender = match self.sender.lock() {
            Ok(sender) => sender,
            Err(poisoned) => {
                poisoned.into_inner().take();
                return false;
            }
        };
        let until = until.min(self.end);
        sender
            .take()
            .is_some_and(|tx| Instant::now() < until && tx.send(until).is_ok())
    }
}
