from __future__ import annotations

from .offline import reject
from .selection import selected_cases

from support._backend_checks import (
    DETERMINISTIC, INCONSISTENT, PREVIOUS_ATTEMPT,
)


def check_storage_takeover_selection():
    reject("未知", selected_cases, "storage-takeover", "attempt::spot_resource_limit_is_final", None)
    if selected_cases("storage-takeover", None, "spot-faults") != {PREVIOUS_ATTEMPT, INCONSISTENT, DETERMINISTIC}:
        raise ValueError("现货故障组与预期不符")
