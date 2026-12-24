from __future__ import annotations

from support._backend_checks import (
    ADMISSION_GROUPS, CLAIM_SCHEDULE, CONTROL_CASES, CURRENT_ADMISSION, FAULT_GROUPS, LINUX_INPUTS,
    LINUX_INPUT_DIGESTS, TARGET_WORKER_CASES, LOCAL_GROUPS, PRIVATE_PROBES, PROBE, READINESS,
    READINESS_CASE, SOURCE_EXECUTION, STOP_CHANNEL, TAKEOVER_DISCOVERY, TAKEOVER_GROUPS, TREE, TREE_CASE,
    WORKER_SCHEDULE_CASES, WORKER_STORAGE_CASES, check_fault_scenarios, diagnostic_scope,
)

MEMORY_STOP = "control::memory_stop_prevents_restart"
MEMORY_STOP_GROUP = "memory-stop"


def selected_cases(area, case, group):
    if case is None and group is None:
        return None
    if case is not None and group is not None:
        raise ValueError("只能选择一个用例或组")
    if area == "worker-local" and case == MEMORY_STOP:
        raise ValueError("必须通过独立停验监督组执行，禁止作为普通 Worker 用例执行")
    if area == "worker-local" and group == MEMORY_STOP_GROUP:
        return {MEMORY_STOP}
    selectors = {
        "worker-local": (LOCAL_GROUPS, TARGET_WORKER_CASES
                         | (CLAIM_SCHEDULE if group == "claim-schedule" else set())
                         | (STOP_CHANNEL if group == "stop-channel" else set())
                         | (READINESS_CASE if group == READINESS else TREE_CASE if group == TREE else set())),
        "storage-admission": (ADMISSION_GROUPS, CURRENT_ADMISSION | {SOURCE_EXECUTION}),
        "storage-takeover": (TAKEOVER_GROUPS, TAKEOVER_DISCOVERY),
    }
    if area not in selectors:
        raise ValueError("定向验证只适用于本地 Worker、受理或接管")
    groups, baseline = selectors[area]
    selected = {case} if case is not None else groups.get(group)
    if not selected or not selected <= baseline:
        raise ValueError("用例或组为空、未知或不属于指定区域")
    if area == "storage-takeover":
        scope = diagnostic_scope(area, selected)
        if group in FAULT_GROUPS and (scope != group.removesuffix("-faults") or selected != set(FAULT_GROUPS[group])):
            raise ValueError("故障组选择与登记不一致")
    return selected


def worker_selection(selected, *, linux):
    """只展开业务选择。首次认领调度有独立目标，不能拼到 storage 中。"""
    check_fault_scenarios()
    if (CONTROL_CASES & LINUX_INPUTS.keys() or CLAIM_SCHEDULE & WORKER_STORAGE_CASES
            or not CLAIM_SCHEDULE or LINUX_INPUTS.keys() != LINUX_INPUT_DIGESTS.keys()):
        raise ValueError("Worker 业务清单重叠或输入登记不符")
    if linux and selected is None:
        return "storage", tuple(sorted(WORKER_SCHEDULE_CASES))
    if linux and selected == CLAIM_SCHEDULE:
        return "claim_schedule", tuple(sorted(CLAIM_SCHEDULE))
    allowed = TARGET_WORKER_CASES if linux else CONTROL_CASES | PRIVATE_PROBES | {PROBE}
    if not selected or not selected <= allowed:
        raise ValueError("当前入口不支持该 Worker 业务选择")
    if len(selected) > 1 and selected not in (CONTROL_CASES, LOCAL_GROUPS["lifecycle"], LOCAL_GROUPS["terminal"]):
        raise ValueError("Worker 业务组不得混选")
    if selected & PRIVATE_PROBES:
        return "storage", tuple(name for name in FAULT_GROUPS["process-faults"] if name in selected)
    return "storage", tuple(sorted(selected))
