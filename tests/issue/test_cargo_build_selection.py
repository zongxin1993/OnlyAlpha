from __future__ import annotations

from .offline import reject

from support._backend_checks import (
    CARGO_GAPS, CARGO_REFERENCE, LINUX_CHECKS, check_cargo_case, linux_build_request,
    linux_worker_inputs,
)


def check_cargo_build_selection():
    # 普通用途与编译器故障注入分开。八项专项缺口不因普通构建审批而消失。
    if len(set(CARGO_GAPS)) != 8 or any(not item for item in CARGO_GAPS):
        raise ValueError("编译器故障专项的八项缺口清单不完整")
    reject("例号", check_cargo_case, LINUX_CHECKS["build"], 7)
    check_cargo_case(CARGO_REFERENCE, 7)
    # 纯选择对照不调用 Cargo 或 Docker。普通构建只按实际目标和输入检查。
    if linux_build_request("build") != LINUX_CHECKS["build"]:
        raise ValueError("普通构建命令不符")
    reject("用途", linux_build_request, "unknown")
    reject("输入", linux_worker_inputs, {"unknown"})
