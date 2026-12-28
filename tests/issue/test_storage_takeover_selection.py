from __future__ import annotations

import errno
import io
from collections import Counter
from contextlib import contextmanager, nullcontext, redirect_stderr, redirect_stdout
from unittest.mock import patch

from .offline import reject
from .selection import selected_cases

from support import _backend_checks as backend
from support._backend_checks import (
    CANCEL_ACTIVE, CANCEL_QUEUED, CAPABILITIES, DETERMINISTIC, DIAGNOSTICS, EXHAUSTED,
    EXIT, HISTORY, INCONSISTENT, LATE_WORKER, PRESSURE, PREVIOUS_ATTEMPT, QUEUE, RECOVER,
    PUBLICATION_REPLY_LOSS, RESIDENT, SIGNALS, SPOT, TAKEOVER_CASES, Case, check_takeover_receipts,
    diagnostic_scope, read_observations, scenario_complete, scenario_plan, takeover_plan,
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


def check_host_io_failure():
    @contextmanager
    def space(fail_before):
        if fail_before:
            raise OSError(errno.EIO, "private error", "/private/config")
        yield None, None
        raise OSError(errno.EIO, "private cleanup", "/private/config")

    for before, reason in ((True, "environment"), (False, "final_cleanup")):
        with (patch.object(backend, "Progress") as progress,
              patch.object(backend, "selected_space", return_value=space(before)),
              patch.object(backend, "linux_build", return_value=nullcontext()),
              patch.object(backend, "run_paired_cases", return_value=(0, 3, 3)) as cases,
              redirect_stderr(io.StringIO()) as err, redirect_stdout(io.StringIO()) as out):
            status = backend.run_storage("storage-takeover", None)
        events = progress.return_value.write.call_args_list
        errors = [call.kwargs for call in events if call.args[0] == "host_error"]
        if (status != 1 or cases.called == before or len(errors) != 1 or errors[0].get("errno") != errno.EIO
                or errors[0].get("reason") != reason or not errors[0].get("location")
                or "private" in err.getvalue() + out.getvalue() + str(errors)):
            raise ValueError("宿主 I/O 失败应记录阶段、工程位置和错误号，禁止输出私有字段")
        count = 0 if before else 3
        progress.return_value.finish.assert_called_once_with(1, count, count)


def check_storage_takeover_selection():
    check_takeover_receipts()
    check_redacted_runtime_failure()
    check_host_io_failure()
    expected = {
        "control": {SIGNALS, CANCEL_ACTIVE, PRESSURE},
        "supervision": {PRESSURE, EXIT, LATE_WORKER},
        "queue": {HISTORY, RESIDENT, RECOVER, PUBLICATION_REPLY_LOSS, QUEUE, CANCEL_QUEUED, EXHAUSTED},
        "spot": {SPOT},
    }
    if set.union(*expected.values()) != TAKEOVER_CASES:
        raise ValueError("接管主例与应验证的场景不符")
    reject("未知", selected_cases, "storage-takeover", CAPABILITIES, None)
    if any(case.name == CAPABILITIES for case in takeover_plan(None, True)):
        raise ValueError("接管或延长验证意外触发了发版双映像核验")
    if (diagnostic_scope("storage-takeover", {CAPABILITIES}) != "spot"
            or takeover_plan({CAPABILITIES}, False) != [Case("linux", "diagnostic", CAPABILITIES)]):
        raise ValueError("发版双映像核验未独立绑定原现货诊断空间")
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
    recovery = "attempt::spot_recovery_publishes_original_run"
    selected = selected_cases("storage-takeover", recovery, None)
    if (diagnostic_scope("storage-takeover", selected) != "spot"
            or takeover_plan(selected, False) != [Case("linux", "diagnostic", recovery)]
            or any(item.name == recovery for item in takeover_plan(None, False))):
        raise ValueError("现货接管成功单例只能在现货诊断空间运行一次")
    scenario, = scenario_plan(recovery)
    counts = Counter(lock=1, admit=2, lease=1, claimed=2, dispatched=2, child_started=2,
                     child_lifetime=2, reaped=2, verified=2, worker_ready=3, worker_exit=3)
    if not scenario_complete(scenario, counts, ["BACKTEST"], []):
        raise ValueError("一个原 Run 两次执行、发布后空闲重启的证据未通过核销")
    for key in ("lease", "claimed", "reaped", "verified", "worker_exit"):
        if scenario_complete(scenario, counts - Counter({key: 1}), ["BACKTEST"], []):
            raise ValueError(f"现货接管缺少 {key} 仍然通过")
    if scenario_complete(scenario, counts, ["BACKTEST", "BACKTEST"], []):
        raise ValueError("现货接管将两次受理计作同一作业")
