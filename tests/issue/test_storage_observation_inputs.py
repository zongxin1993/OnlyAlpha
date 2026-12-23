from __future__ import annotations

from uuid import UUID

from .offline import reject
from support._backend_checks import (
    DATABASE_FIELDS, MANUAL_FIXTURES, MIGRATION, OBSERVATION_DENIALS, PREFIX, STORAGE_FIELDS,
    BUSINESS_FIELDS, INGEST_FIELDS, SOURCE_EXECUTION, case_fields, case_inputs,
    derived_run, verify_source_executions, verify_source_start,
)
from support.libraries import checked_discovery


def check_storage_observation_inputs():
    config = {name: name for name in STORAGE_FIELDS}
    for name in OBSERVATION_DENIALS | {MIGRATION}:
        values = case_fields(config, name)
        expected = DATABASE_FIELDS | MANUAL_FIXTURES if name == MIGRATION else {
            "POSTGRES_DSN", "POSTGRES_READER_DSN", "POSTGRES_BUILDER_DSN",
            "POSTGRES_TEST_DATABASE", "POSTGRES_SEMANTIC_STORE_ID",
        }
        if values != {PREFIX + key: PREFIX + key for key in expected} or case_inputs(None, config, values, name, ()):
            raise ValueError("受理观察或迁移用例收到了其他用途的输入")
    if case_fields(config, SOURCE_EXECUTION).keys() != {PREFIX + k for k in BUSINESS_FIELDS | INGEST_FIELDS}:
        raise ValueError("来源执行的业务输入与应有权限不符")
    listing = SOURCE_EXECUTION + ": test\n"
    reject("缺少", checked_discovery, MIGRATION + ": test\n", "", {SOURCE_EXECUTION})
    reject("忽略", checked_discovery, listing, listing, {SOURCE_EXECUTION})
    verify_source_start(0)
    verify_source_start(69_999_999_999)
    for elapsed_ns in (-1, 70_000_000_000, 70_000_000_001):
        reject("准备时间", verify_source_start, elapsed_ns)
    check_source_receipts()


def check_source_receipts():
    def uid(i):
        return str(UUID(int=i, version=4))

    day = "00371fb9648aad483baf497ebcbaaaed111688f765ec133df1b7086f450edb85"
    records = []
    history = {}
    for i, name in enumerate(("query", "csv", "jsonl", "parquet", "recorded_a"), 1):
        command = uid(i)
        run = derived_run("BACKTEST", command)
        history["BACKTEST", run, command] = "0" * 64
        records.append(f"source {name} {uid(i+10)} {i:064x} {i+10:064x} {command} {run} "
                       f"{uid(i+20)} {i+20:064x} {day}")
    verify_source_executions({}, history, records)
    reject("缺失", verify_source_executions, {}, history, records[:-1])
    reject("历史", verify_source_executions, {}, {}, records)
    reject("错绑", verify_source_executions, {}, history,
           [records[0].replace(uid(21), uid(22)), *records[1:]])
    reject("错绑", verify_source_executions, {}, history,
           [records[0].replace(uid(1), uid(31)), *records[1:]])
    for wrong in (records[0].replace("query", "csv"),
                  records[0].replace(day, "78826b87bba22de2edee1568ebe8a25c3845dfc18fb4896182b9418460642d1c"),
                  records[0].replace(day, "2bdfa14459a7acd7a99cb41e2ce9a174cb231f22bef8a4bf7f2402960104f605")):
        reject("来源", verify_source_executions, {}, history, [wrong, *records[1:]])
