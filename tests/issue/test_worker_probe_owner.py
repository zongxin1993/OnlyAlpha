from __future__ import annotations

from support._backend_checks import (
    probe_owner,
)


def check_worker_probe_owner():
    for platform, owner, private, expected in (
        ("linux", 1, True, True), ("linux", 315, False, True), ("host", 315, False, True),
        ("linux", 315, True, False), ("linux", 1, False, False), ("host", 1, True, False),
        ("linux", True, True, False), ("linux", 0, False, False), ("other", 315, False, False),
    ):
        if probe_owner(platform, owner, private) != expected:
            raise ValueError("测试进程 PID 与实际运行方式错绑")
