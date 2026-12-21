//! 首次认领占用槽 0 的位置。直接核对控制端使用的私有构造路径。
#[path = "../../src/worker/schedule.rs"]
mod schedule;

use schedule::{Control, Operation, Schedule, ScheduleError};
use std::time::{Duration, Instant};

#[test]
fn first_claim_reserves_the_second_slot_and_both_renewals() {
    let first = Instant::now();
    let mut queue = Schedule::after_first_claim(first);
    for command in [Control::Finish(1), Control::Command, Control::Finish(0)] {
        queue.enqueue(command).unwrap();
    }
    assert_eq!(queue.begin(first).unwrap_err(), ScheduleError::Busy);
    for (second, expected) in [
        (6, Operation::Renew(1)),
        (12, Operation::Control(Control::Finish(1))),
        (18, Operation::Control(Control::Command)),
        (24, Operation::Control(Control::Finish(0))),
        (30, Operation::Renew(0)),
        (36, Operation::Renew(1)),
        (42, Operation::Idle),
    ] {
        let at = first + Duration::from_secs(second);
        assert_eq!(queue.next_start(), at);
        let window = queue.begin(at + Duration::from_secs(1)).unwrap();
        assert_eq!(window.operation(), expected);
        let end = at + Duration::from_secs(6);
        assert_eq!(window.deadline(), end);
        queue.complete(window, end).unwrap();
    }
}

#[test]
fn late_second_slot_or_receipt_stops_new_work() {
    let first = Instant::now();
    let at = first + Duration::from_secs(6);
    let mut late = Schedule::after_first_claim(first);
    let mut expired = Schedule::after_first_claim(first);
    assert_eq!(
        late.begin(at + Duration::from_nanos(1_000_000_001))
            .unwrap_err(),
        ScheduleError::Missed
    );
    let window = expired.begin(at).unwrap();
    let after = window.deadline() + Duration::from_nanos(1);
    assert_eq!(expired.complete(window, after), Err(ScheduleError::Missed));
    for queue in [&mut late, &mut expired] {
        assert_eq!(queue.enqueue(Control::Command), Err(ScheduleError::Stopped));
        assert_eq!(queue.begin(at).unwrap_err(), ScheduleError::Stopped);
    }
}
