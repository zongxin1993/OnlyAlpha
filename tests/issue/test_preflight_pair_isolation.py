from __future__ import annotations

from unittest.mock import patch

from .offline import reject
from support import _backend_checks as checks

from support._backend_checks import (
    new_connection, parse_pair_fields, preflight_payload, require_isolated_role,
    reserve_pair_identity, verify_desktop_loopback,
)


def check_preflight_pair_isolation():
    for platform, listener in (("linux", "LISTEN 0 4096 127.0.0.1:25433 0.0.0.0:*\n"),
                               ("darwin", "p123\nf20\nn127.0.0.1:25433\n")):
        with patch("sys.platform", platform), patch.object(checks, "inspect_output") as inspect:
            inspect.return_value = listener
            checks.verify_database_listener(25433)
            for rows in ("", listener * 2, listener.replace("127.0.0.1", "0.0.0.0"),
                         listener.replace("127.0.0.1", "[::]"), listener.replace("25433", "25434")):
                inspect.return_value = rows
                reject("回环", checks.verify_database_listener, 25433)
    reject("重复", parse_pair_fields, "ONLYALPHA_X=1\nONLYALPHA_X=2\n")
    reject("重复", parse_pair_fields, "PATH=/tmp\n")
    reject("越权", preflight_payload, {"ONLYALPHA_DEPLOYMENT_ISSUER_FILE": "wrong"})
    reject("用途", require_isolated_role, "unknown")
    desktop = {"HostNetworkingEnabled": True, "SettingsVersion": 45}
    verify_desktop_loopback("4.91.0", desktop)
    for invalid in ({}, {"EnableHostNetworking": True}, dict(desktop, HostNetworkingEnabled=1),
                    dict(desktop, HostNetworkingEnabled=False), dict(desktop, EnhancedContainerIsolation=True),
                    dict(desktop, EnableHostNetworking=False)):
        reject("本机网络", verify_desktop_loopback, "4.91.0", invalid)
    reject("本机网络", verify_desktop_loopback, "4.33.9", desktop)
    for bad in (set(), {"old"}, {"old", "x", "y"}, {"new"}):
        reject("服务端", new_connection, {"old"}, bad)
    if new_connection({"old"}, {"old", "new"}) != "new":
        raise ValueError("未能定位本批服务端连接")
    shared, local = {}, set()
    for kind in ("PostgreSQL", "ClickHouse", "PostgreSQL 登录", "ClickHouse 登录", "语义库"):
        reserve_pair_identity(shared, local, "diagnostics/a/admission", kind, "original")
        reserve_pair_identity(shared, set(), "diagnostics/a/admission", kind, "original")
        reject("重复", reserve_pair_identity, shared, local, "diagnostics/a/admission", kind, "original")
        for other in ("diagnostics/a/process", "formal/b/admission"):
            reject("重复", reserve_pair_identity, shared, set(), other, kind, "original")
