from __future__ import annotations

from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from .offline import reject
from .selection import selected_cases, worker_selection
from support import _backend_checks as checks

from support._backend_checks import (
    CLAIM_SCHEDULE, CONTROL_CASES, LOCAL_GROUPS, PRIVATE_PROBES, PROBE, PROCESS_PROBES, SERIES,
    TERMINAL_OBSERVATIONS, WORKER_SCHEDULE_CASES, linux_worker_inputs,
)


def check_worker_group_selection():
    probe_path = checks.LINUX_INPUTS[PROBE]
    series_path = checks.LINUX_INPUTS[SERIES]
    day = checks.LOCAL_INPUTS[SERIES]
    program = object.__new__(checks.LinuxProgram)
    program.executable, program.files = Path("/storage"), {}
    for container in (False, True):
        program.build = SimpleNamespace(container=container)
        for target, expected in ((None, {}), (probe_path, {checks.MARKET_WASM: probe_path}),
                                 (series_path, {day: str(Path(series_path).parents[1])})):
            mounts = [(Path(target), target)] if target else []
            with patch.object(checks, "linux_mount", return_value=[]):
                command, env = program.worker_command(private=True, inputs=mounts)
            bindings = [command[i + 1] for i, arg in enumerate(command) if arg == "-e"]
            if (bindings != ([f"{k}={v}" for k, v in expected.items()] if container else [])
                    or {k: env[k] for k in (day, checks.MARKET_WASM) if k in env} != ({} if container else expected)):
                raise ValueError("Worker 只允许读取本例实际交付的输入")
    program.build = SimpleNamespace(container=False)
    reject("未登记", program.worker_command, private=False, inputs=[(Path("/other"), "/other")])
    reject("重复", program.worker_command, private=False, inputs=[(Path(probe_path), probe_path)] * 2)
    reject("约定路径", program.worker_command, private=True, inputs=[(Path("/other"), probe_path)])
    lease = "attempt::lease_expiry_requires_the_same_attempt_and_database_deadline"
    if (selected_cases("worker-local", lease, None) != {lease}
            or worker_selection({lease}, linux=True) != ("storage", (lease,))
            or linux_worker_inputs([lease]) or lease in WORKER_SCHEDULE_CASES):
        raise ValueError("租约期限反例只能在正式目标上独立无库运行")
    reject("不支持", worker_selection, {lease}, linux=False)
    stop = "control::memory_stop_prevents_restart"
    if selected_cases("worker-local", None, "memory-stop") != {stop}:
        raise ValueError("停验监督未独立选择原用例")
    reject("独立停验", selected_cases, "worker-local", stop, None)
    reject("只能选择", selected_cases, "worker-local", lease, "memory-stop")
    reject("不支持", worker_selection, {stop}, linux=False)
    reject("不支持", worker_selection, {stop}, linux=True)
    # 只有原子进程的首个绑定帧能登记 PID。重放、错序和换绑均不能继续派发。
    frame = b"B" + (2).to_bytes(4, "big") + (42).to_bytes(4, "big") + bytes(range(16))
    if checks.memory_stop_pid(frame, b"B", 2, 0) != 42:
        raise ValueError("停验子进程登记错误")
    reject("停验控制帧", checks.memory_stop_pid, frame, b"B", 3, 0)
    reject("停验控制帧", checks.memory_stop_pid, frame, b"P", 2, 0)
    reject("停验控制帧", checks.memory_stop_pid, frame, b"B", 2, 42)
    reject("停验控制帧", checks.memory_stop_pid, b"T" + frame[1:], b"T", 2, 43)
    # 监督必须先通过原通道交付许可。健康通道不得被记作退出或日志故障。
    end = checks.monitor_ns() + 5 * checks.SECOND
    with checks.memory_stop_outputs() as outputs:
        checks.check_stop_delivery(outputs, frame, end)
        for failure in ("front_exit", "log_failure"):
            reject("故障", checks.check_stop_delivery, outputs, frame, end, expected=failure)
        outputs[1].close()
        checks.check_stop_delivery(outputs, frame, end, expected="log_failure")
        reject("故障", checks.check_stop_delivery, outputs, frame, end, expected="front_exit")
    for group, expected in ((None, WORKER_SCHEDULE_CASES), ("control", CONTROL_CASES),
                            ("series", {SERIES}), ("probe", {PROBE}),
                            ("lifecycle", PROCESS_PROBES.keys()), ("terminal", TERMINAL_OBSERVATIONS.keys()),
                            ("claim-schedule", CLAIM_SCHEDULE)):
        selected = LOCAL_GROUPS[group] if group else None
        target, names = worker_selection(selected, linux=True)
        if set(names) != expected or len(names) != len(expected):
            raise ValueError("Worker 业务选择缺少或重复用例")
        if group == "claim-schedule":
            if target != "claim_schedule":
                raise ValueError("首次认领混入 storage")
            continue
        if target != "storage":
            raise ValueError("Worker 业务目标错绑")
        expected_inputs = {None: {SERIES, PROBE}, "series": {SERIES}, "probe": {PROBE},
                           "terminal": {PROBE}}.get(group, set())
        if linux_worker_inputs(names) != expected_inputs:
            raise ValueError("Worker 按用途选择的输入不符")
    for selected in (None, CLAIM_SCHEDULE, {SERIES}, set()):
        reject("不支持", worker_selection, selected, linux=False)
    reject("混选", worker_selection, PRIVATE_PROBES, linux=True)
    reject("不支持", worker_selection, CLAIM_SCHEDULE | CONTROL_CASES, linux=True)
