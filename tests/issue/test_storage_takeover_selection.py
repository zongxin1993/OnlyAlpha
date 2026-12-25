from __future__ import annotations

import io
from contextlib import redirect_stderr

from .offline import reject
from .selection import selected_cases

from support._backend_checks import (
    CANCEL_ACTIVE, CANCEL_QUEUED, CAPABILITIES, DETERMINISTIC, DIAGNOSTICS, EXHAUSTED,
    EXIT, HISTORY, INCONSISTENT, LATE_WORKER, PRESSURE, PREVIOUS_ATTEMPT, QUEUE, RECOVER,
    PUBLICATION_REPLY_LOSS, RESIDENT, SIGNALS, SPOT, TAKEOVER_CASES, Case, check_takeover_receipts,
    read_observations,
)


def check_redacted_runtime_failure():
    class Events:
        def __init__(self):
            self.rows = []

        def write(self, event, case, **fields):
            self.rows.append((event, fields))

    for message, fault in (
        (b"fatal runtime error: stack overflow, aborting\n", "stack_overflow"),
        (b"memory allocation of 33554432 bytes failed\n", "allocation_failed"),
    ):
        events = Events()
        stream = io.BytesIO(b"private=" + message + b"private\n" + message)
        with redirect_stderr(io.StringIO()) as err:
            facts, stages, invalid = read_observations(
                stream, events, Case("linux", "first", RESIDENT), sensitive=True,
            )
        if (events.rows != [("runtime_failure", {"fault": fault})]
                or err.getvalue() != f"Rust 运行时异常 {fault}\n"
                or facts or stages or invalid):
            raise ValueError("受保护用例未准确识别运行时故障或泄露了原始输出")


def check_storage_takeover_selection():
    check_takeover_receipts()
    check_redacted_runtime_failure()
    expected = {
        "control": {SIGNALS, CANCEL_ACTIVE, PRESSURE},
        "supervision": {PRESSURE, EXIT, LATE_WORKER},
        "queue": {HISTORY, RESIDENT, RECOVER, PUBLICATION_REPLY_LOSS, QUEUE, CANCEL_QUEUED, EXHAUSTED},
        "spot": {CAPABILITIES, SPOT},
    }
    if set.union(*expected.values()) != TAKEOVER_CASES:
        raise ValueError("接管主例与应验证的场景不符")
    for group, cases in expected.items():
        if selected_cases("storage-takeover", None, group) != cases:
            raise ValueError(f"接管分组错绑 {group}")
    diagnostics = {
        "attempt::spot_replay_after_lost_ownership": SPOT,
        "attempt::spot_cancel_with_duplicate_tail": SPOT,
        "supervision::pressure_renews_both_slots": PRESSURE,
        "supervision::pressure_never_reads_output": PRESSURE,
        "supervision::exit_stops_after_three_failures": EXIT,
        "supervision::exit_interrupts_after_start": EXIT,
        "supervision::exit_rejects_contradictory_response": EXIT,
        "attempt::queue_isolates_jobs_in_batch": QUEUE,
        "attempt::queue_dispatches_past_blocked_page": QUEUE,
    }
    if DIAGNOSTICS != diagnostics:
        raise ValueError("接管诊断缺项或与原主例错绑")
    reject("未知", selected_cases, "storage-takeover", "attempt::spot_resource_limit_is_final", None)
    if selected_cases("storage-takeover", None, "spot-faults") != {PREVIOUS_ATTEMPT, INCONSISTENT, DETERMINISTIC}:
        raise ValueError("现货故障组与预期不符")
