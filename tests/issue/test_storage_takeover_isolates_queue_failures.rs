takeover_cases! {
    storage_takeover_isolates_queue_failures {
        queue_isolates_jobs_in_batch => isolate_jobs_in_batch,
        queue_dispatches_past_blocked_page => blocked_page_keeps_next_run_visible,
    }
}
