from __future__ import annotations

from .offline import reject

from support._backend_checks import (
    new_connection, parse_pair_fields, preflight_payload, require_isolated_role,
    reserve_pair_identity, verify_desktop_loopback,
)


def check_preflight_pair_isolation():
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
