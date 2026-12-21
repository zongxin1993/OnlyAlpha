from __future__ import annotations

from .offline import reject
from .selection import worker_selection

from support._backend_checks import (
    CLAIM_SCHEDULE, CONTROL_CASES, LOCAL_GROUPS, PRIVATE_PROBES, PROBE, PROCESS_PROBES, SERIES,
    TERMINAL_OBSERVATIONS, WORKER_SCHEDULE_CASES, linux_worker_inputs,
)


def check_worker_group_selection():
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
