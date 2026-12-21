from __future__ import annotations

import sys

from support._backend_checks import (
    STORAGE_ERRORS, WORKER_INPUTS, exact, test_environment,
)


def schedule_case(target, inputs, discovered, item, progress, *, verify_target):
    env = test_environment()
    key = WORKER_INPUTS.get(item.name)
    if key:
        if not inputs.get(key):
            raise ValueError(f"缺少 {key}")
        env[key] = inputs[key]
    try:
        facts = exact([str(target)], env, discovered, item, progress)
    except STORAGE_ERRORS:
        # 原执行错误优先，收尾复核失败单列，不能覆盖原退出码。
        try:
            verify_target()
        except STORAGE_ERRORS as cleanup:
            print(f"调度探针目标复核失败 {cleanup}", file=sys.stderr)
        raise
    verify_target()
    if facts:
        raise ValueError("调度探针产生了非预期工作")
    progress.write("result", item, status="PASS")
    progress.require()
