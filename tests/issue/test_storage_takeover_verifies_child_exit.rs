#[cfg(target_os = "linux")]
takeover_cases! {
    storage_takeover_verifies_child_exit, "child_exit" {
        exit_stops_after_three_failures => stop_after_three_failures,
        exit_interrupts_after_start => interrupt_after_start,
        exit_rejects_contradictory_response => contradictory_rejection,
    }
}
