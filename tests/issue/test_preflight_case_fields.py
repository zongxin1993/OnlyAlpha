from __future__ import annotations

from .offline import reject

from support._backend_checks import (
    DATABASE_FIELDS, LOCAL_PREFLIGHT_CASES, OBSERVER, PREFIX, RECHECK, REQUIRED_PREFLIGHT_CASES,
    STORAGE_FIELDS, case_fields, run_preflight,
)


def check_preflight_case_fields():
    reject("19 项", run_preflight, [], LOCAL_PREFLIGHT_CASES, {}, None)
    reject("越权", run_preflight, [], REQUIRED_PREFLIGHT_CASES, {"ONLYALPHA_POSTGRES_DSN": "extra"}, None)
    config = {name: name for name in STORAGE_FIELDS}
    reject("独立签发", case_fields, config, RECHECK)
    observed = case_fields(config, OBSERVER)
    observation_fields = DATABASE_FIELDS | {"LINUX_RESEARCH_BIN_A", "STORAGE_TEST_RUNTIME_GENERATION"}
    if observed != {PREFIX + key: PREFIX + key for key in observation_fields}:
        raise ValueError("队列观察必须满足只读预检，禁止摄取、签发和可写文件根")
