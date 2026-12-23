from __future__ import annotations

import os
from unittest.mock import patch

from .offline import reject
from support import _backend_checks as checks

from support._backend_checks import (
    DATABASE_FIELDS, LOCAL_PREFLIGHT_CASES, OBSERVER, PREFIX, RECHECK, REQUIRED_PREFLIGHT_CASES,
    STORAGE_FIELDS, case_fields, run_preflight,
)


def check_preflight_case_fields():
    local = {"preflight_rejects_missing_postgres_configuration",
             "preflight_rejects_non_test_database_configuration"}
    if LOCAL_PREFLIGHT_CASES != local or not local < REQUIRED_PREFLIGHT_CASES:
        raise ValueError("本机无库预检未严格限定为两个配置反例")
    with patch.dict(os.environ, {"DATABASE_URL": "unregistered"}, clear=True):
        reject("额外输入", checks.run_local_preflight)
    with (patch.dict(os.environ, {}, clear=True), patch.object(checks, "HostTarget") as target,
          patch.object(checks, "backend_output"), patch("builtins.print")):
        target.return_value.found = REQUIRED_PREFLIGHT_CASES
        target.return_value.run.return_value = 1
        if checks.run_local_preflight() != 1:
            raise ValueError("局部预检丢失原退出码")
        target.assert_called_once_with("preflight", REQUIRED_PREFLIGHT_CASES, local=True)
        target.return_value.run.assert_called_once_with({"RUST_TEST_THREADS": "1"}, selected=local)
    wrong = (REQUIRED_PREFLIGHT_CASES - local) | {"other", "unexpected"}
    for found in (local, wrong, REQUIRED_PREFLIGHT_CASES | {"extra"}):
        reject("用例名称", run_preflight, [], found, {}, None)
    reject("越权", run_preflight, [], REQUIRED_PREFLIGHT_CASES, {"ONLYALPHA_POSTGRES_DSN": "extra"}, None)
    config = {name: name for name in STORAGE_FIELDS}
    reject("独立签发", case_fields, config, RECHECK)
    observed = case_fields(config, OBSERVER)
    observation_fields = DATABASE_FIELDS | {"LINUX_RESEARCH_BIN_A", "STORAGE_TEST_RUNTIME_GENERATION"}
    if observed != {PREFIX + key: PREFIX + key for key in observation_fields}:
        raise ValueError("队列观察必须满足只读预检，禁止摄取、签发和可写文件根")
