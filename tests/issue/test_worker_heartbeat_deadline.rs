#[test]
fn heartbeats_and_control_work_have_reserved_deadlines() {
    let start = Instant::now();
    let mut schedule = Schedule::new(start);
    for round in [0, 30, 60] {
        for request in [Control::Finish(1), Control::Command, Control::Finish(0)] {
            schedule.enqueue(request).unwrap();
            assert_eq!(schedule.enqueue(request), Err(ScheduleError::Busy));
        }
        assert_eq!(
            schedule.enqueue(Control::Finish(2)),
            Err(ScheduleError::InvalidSlot)
        );
        for (offset, operation) in [
            (0, Operation::Renew(0)),
            (6, Operation::Renew(1)),
            (12, Operation::Control(Control::Finish(1))),
            (18, Operation::Control(Control::Command)),
            (24, Operation::Control(Control::Finish(0))),
        ] {
            let at = start + Duration::from_secs(round + offset);
            assert_eq!(schedule.next_start(), at);
            let issued = schedule.begin(at + Duration::from_secs(1)).unwrap();
            assert_eq!(issued.operation(), operation);
            assert_eq!(issued.deadline(), at + Duration::from_secs(6));
            schedule
                .complete(issued, at + Duration::from_secs(6))
                .unwrap();
        }
    }
    let first = schedule.begin(start + Duration::from_secs(90)).unwrap();
    assert_eq!(first.deadline(), start + Duration::from_secs(95));
    check_deferred_dispatch();
    diagnostics::check_exit_order();
}
