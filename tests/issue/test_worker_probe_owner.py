from __future__ import annotations

from types import SimpleNamespace
from unittest.mock import patch

from .offline import reject
from support import _backend_checks as checks
from support._backend_checks import probe_owner


def check_worker_probe_owner():
    case = checks.Case("linux", "local", min(checks.PRIVATE_PROBES))
    for platform, machine in (("linux", "x86_64"), ("darwin", "arm64")):
        with (patch("sys.platform", platform), patch("os.uname", return_value=SimpleNamespace(machine=machine))):
            cmd = ["docker", "run", "--init=false", "--entrypoint", "/tests/storage", checks.linux_builder().image]
            checks.check_probe_command(cmd, case, True)
            reject("原进程", checks.check_probe_command, cmd, case, False)
            reject("原进程", checks.check_probe_command, cmd[:-1] + ["other"], case, True)
            reject("原进程", checks.check_probe_command, cmd[:2] + cmd[3:], case, True)
    with (patch("sys.platform", "linux"), patch("os.uname", return_value=SimpleNamespace(machine="aarch64"))):
        checks.check_probe_command(["/tests/storage"], case, False)
        reject("原进程", checks.check_probe_command, cmd, case, True)
    for platform, owner, private, expected in (
        ("linux", 1, True, True), ("linux", 315, False, True), ("host", 315, False, True),
        ("linux", 315, True, False), ("linux", 1, False, False), ("host", 1, True, False),
        ("linux", True, True, False), ("linux", 0, False, False), ("other", 315, False, False),
    ):
        if probe_owner(platform, owner, private) != expected:
            raise ValueError("测试进程 PID 与实际运行方式错绑")
